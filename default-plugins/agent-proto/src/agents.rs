//! Which panes hold coding agents, and what they are showing.
//!
//! There is no registry to keep in step. An agent is a terminal pane from the last
//! session snapshot whose command or title names a known agent, plus any pane id the
//! user registered by hand. A pane that closes stops being an agent because it stops
//! being in the snapshot, which is one less thing that can go stale.
//!
//! `AgentPane::command` is what the pane is running *now*, not what it was launched
//! with — see `tools::pane_running_command`. Detection would find almost nothing
//! otherwise: a pane you opened as a shell and then typed `claude` into was launched
//! with no command at all.

mod runs;
pub use runs::{
    entry_event_id, push_summary_entry, run_entry, run_event_id, run_id, run_id_kind, run_title,
    session_run_id, short_run_id, stored_run_id, AgentRun, AgentRunHeader, RunEntry, RunEntryKind,
    RunOutcome,
};
pub mod rows;
mod summaries;
pub use summaries::{
    local_summary, parse_summary, prompt_title, rename_title, run_summary_request_body,
    stamp_summary, summary_request_body, summary_tail, summary_toast, waiting_toast,
    worth_summarizing, Summaries, Summary,
};
mod history;
pub use history::{age_gutter, now_ms, short_age, EntryPresentation};
mod presentation;
pub(crate) use presentation::running_state;
pub use presentation::{tab_project_label, tab_project_labels};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub use yinz_types::agent::control::submitted_prompt;

/// What each agent's pane showed last poll and for how many polls it has shown it:
/// pane id → (content hash, consecutive unchanged polls).
pub type Activity = BTreeMap<u32, (u64, u32)>;

// The command-line classifier - `KINDS`, `kind_of`, `kind_from_command` - lives in
// `yinz_types::agent` now, because the server reads it too: where a spawned agent pane
// goes is decided before the process has said anything, from the same list `agent-service`
// latches "detected" from. Re-exported so every caller in the plugins keeps one name for it.
pub use crate::agent::{kind_from_command, kind_of, program, KINDS};

// The pane model and its classification live in `project-data`, where plugins that cannot link
// this crate read the same rule.
pub use project_data::agent_pane::{
    checkout_location, classify, detect_kind, is_shell, kind_from_title, AgentPane, AgentStatus,
};

/// Whether a kind the user typed is one we will show to the model.
pub fn valid_kind(kind: &str) -> bool {
    (1..=32).contains(&kind.len())
        && kind
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// What one poll did to a pane's activity, for a caller that acts on how long a pane has
/// been still rather than on the label that stillness draws.
///
/// The busy/idle *label* is derived on every render from the poll counter, so nothing
/// needed this until the daemon grew a reason to act when an agent stops working.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Observed {
    /// The pane is showing something new — the agent is working.
    Busy,
    /// The pane has held still for `polls` consecutive polls.
    ///
    /// `1` is the busy→idle edge. It is a weak signal on its own: any pause inside a turn
    /// crosses it, so a caller that wants an agent to have *stopped* rather than merely
    /// paused waits for a higher count.
    Idle { polls: u32 },
}

/// One poll's reading of a pane, qualified by whether it says anything about the agent.
///
/// A pane's picture moves for reasons that have nothing to do with the process behind it:
/// scrolling back shows old output, and a resize rewraps every line. Sampling the text
/// alone cannot tell those apart from work, so the caller — which can see the scroll flag
/// and the pty's own output clock — says which kind of reading this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sample<'a> {
    /// The pane is showing its live tail, and this text is worth comparing.
    Text(&'a str),
    /// The reading says nothing: the pane is scrolled back, or the picture moved with
    /// nobody writing to the pty. The stretch of stillness continues either way.
    Unusable,
}

/// The comparison key for a pane's content: its words, in order, with everything else
/// dropped.
///
/// Line breaks are not content. A pane rewrapped to a new width holds exactly the words it
/// held before, so hashing the raw text would call a resize a whole new screen; hashing the
/// word sequence calls it what it is. Tokens with no alphanumeric character go too — box
/// drawing, rules and spinner frames redraw constantly without the session changing.
pub fn fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for token in tokens(text) {
        token.hash(&mut hasher);
    }
    hasher.finish()
}

/// The words of a pane, in order: whitespace-separated runs that hold at least one
/// alphanumeric character.
fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split_whitespace()
        .filter(|token| token.chars().any(char::is_alphanumeric))
}

/// Fold one poll's reading into the activity map, and say what that did.
///
/// The hash is `DefaultHasher` over the pane's word sequence: not stable across runs, never
/// persisted, only ever compared with the previous poll's.
///
/// An [`Sample::Unusable`] reading leaves the stored hash alone and counts the poll as more
/// stillness. That is deliberate: a pane the user scrolled back through must neither look
/// like it started working nor lose the hash an in-flight summary is stamped against.
///
/// The first poll of a pane is [`Observed::Busy`] whatever it is showing — one reading
/// cannot tell "working" from "sitting still", and claiming an edge here would call every
/// agent busy the instant the daemon noticed it.
pub fn observe(activity: &mut Activity, pane_id: u32, sample: Sample) -> Observed {
    let text = match sample {
        Sample::Text(text) => text,
        Sample::Unusable => {
            return match activity.get_mut(&pane_id) {
                Some((_, polls)) => {
                    *polls += 1;
                    Observed::Idle { polls: *polls }
                },
                // Nothing to compare against yet, and this reading cannot start the
                // record - the next usable one will.
                None => Observed::Busy,
            };
        },
    };
    let hash = fingerprint(text);
    match activity.get_mut(&pane_id) {
        Some((last, polls)) if *last == hash => {
            *polls += 1;
            Observed::Idle { polls: *polls }
        },
        _ => {
            activity.insert(pane_id, (hash, 0));
            Observed::Busy
        },
    }
}

/// The content hash the activity map holds for a pane, if it has one.
///
/// What a summary is stamped with, so a stale answer or waiting marker cannot be applied
/// to a screen the pane has since left.
pub fn activity_hash(activity: &Activity, pane_id: u32) -> Option<u64> {
    activity.get(&pane_id).map(|(hash, _)| *hash)
}

// ---------------------------------------------------------------------------
// What an agent says about itself
// ---------------------------------------------------------------------------

pub use crate::agent::{
    clean_hint, hook_detail, hook_detail_for, question_text, waiting_detail,
    waiting_needs_a_person, HOOK_DETAIL_CHARS, HOOK_SESSION_END, WAITING_DETAIL_CHARS,
};
use yinz_tile::prelude::{AgentInfo, AgentSource, AgentState};

/// What an agent pane says it is doing, in the three states a row can draw.
///
/// The session's `AgentState` minus `Exited`, which a row draws from the pane's own status
/// rather than from a feed: the feed is what the agent *says*, and an exited agent says nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HookPhase {
    /// The agent is working.
    Busy,
    /// The agent has stopped and is blocked on the user — a permission prompt, a
    /// question, a form.
    Waiting,
    /// The agent finished its turn and is at its prompt.
    Idle,
}

impl HookPhase {
    /// The phase a session-side state draws as, or `None` for an exited agent.
    pub fn from_state(state: AgentState) -> Option<HookPhase> {
        match state {
            AgentState::Busy => Some(HookPhase::Busy),
            AgentState::Waiting => Some(HookPhase::Waiting),
            AgentState::Idle => Some(HookPhase::Idle),
            AgentState::Exited => None,
        }
    }
}

/// What one pane's own hooks have last reported.
///
/// A pane with one of these is not guessed at. The screen-diff heuristic beside it
/// — [`observe`] and [`Activity`] — is inference from a picture, and all it is still
/// trusted for is the idle clock; this is the agent saying so. Where the two disagree,
/// this wins.
///
/// The session carries the record itself (`PaneInfoProcess::agent`), whichever road a report took;
/// a feed is that provider record read back off the manifest. OSC display overrides
/// are applied separately and never change this notification feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookFeed {
    pub phase: HookPhase,
    /// The tool the agent is running, as a few words. `None` outside a tool call.
    #[serde(default)]
    pub detail: Option<String>,
    /// What the agent is blocked on, in one line. `None` outside a wait.
    ///
    /// A separate field from `detail` rather than a reuse of it, because the two are
    /// cleared by different events and read in different places: `detail` names a tool
    /// in a sidebar cell, this names a question in a toast. Sharing one slot would mean
    /// a `PostToolUse` clearing a question it knows nothing about.
    #[serde(default)]
    pub waiting_on: Option<String>,
    /// The agent's own session id, so a session restarted in the same pane can be
    /// told from one that merely went quiet.
    #[serde(default)]
    pub session_id: String,
    /// The folder the *agent* is working in, which is not always the pane's shell
    /// folder — an agent that moved is what this reports, and the shell never heard.
    #[serde(default)]
    pub cwd: Option<String>,
}

impl HookFeed {
    /// The feed a pane's record reads as: one for a record the agent reported itself and is
    /// not exited, none for a spawned-but-silent agent, whose state is the heuristic's to
    /// judge, and none for an exited one.
    pub fn from_agent(agent: &AgentInfo) -> Option<HookFeed> {
        // `Registered` is a person's word for the kind and nothing about the state, so it is
        // not a feed either.
        if agent.source != AgentSource::Reported {
            return None;
        }
        let phase = HookPhase::from_state(agent.state)?;
        Some(HookFeed {
            phase,
            detail: agent.detail.clone(),
            // Clear stale questions as soon as the agent stops waiting.
            waiting_on: (phase == HookPhase::Waiting)
                .then(|| agent.waiting_on.clone())
                .flatten(),
            session_id: agent.session_id.clone().unwrap_or_default(),
            cwd: agent.cwd.clone(),
        })
    }
}

/// Pane id → what that pane's own hooks last said.
pub type HookFeeds = BTreeMap<u32, HookFeed>;

/// The phase one hook event names, or `None` for an event that says nothing about
/// the agent's state — an unrecognised name, or a notification that is not about
/// the user being waited on.
///
/// `SessionEnd` is `None` here too, and deliberately: it does not move a feed to a
/// state, it ends one. Callers check [`HOOK_SESSION_END`] first.
pub fn hook_phase(kind: &str, event: &crate::wire::AgentHook) -> Option<HookPhase> {
    crate::agent::hook_state_for(kind, event).and_then(HookPhase::from_state)
}

/// The record `agent_register` writes for a pane: the kind a person gave it, `idle` as a
/// placeholder for a state nobody has reported, and `Registered` so every reader knows which.
/// The agent's own reports replace it whole, as any record replaces any other.
pub fn registered_agent(kind: &str, cwd: Option<String>) -> AgentInfo {
    AgentInfo {
        kind: kind.to_owned(),
        state: AgentState::Idle,
        source: AgentSource::Registered,
        detail: None,
        waiting_on: None,
        wait_reason: None,
        wait_needs_a_person: false,
        cwd,
        session_id: None,
        run_id: None,
    }
}

#[cfg(test)]
#[path = "unit/agents.rs"]
mod tests;
