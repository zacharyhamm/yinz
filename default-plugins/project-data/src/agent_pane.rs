//! A terminal pane as agent detection sees it, and the rule that decides which kind it runs.
//!
//! The agent service latches kinds with this rule and sends its panes over the wire. Launch
//! plugins read those panes back and apply the same rule, so all of them agree on what is
//! an agent. It sits here, rather than with the rest of the agent models in `agent-proto`,
//! because builtin Rust plugins link this crate and may not link that one.

use crate::location::Location;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use yinz_tile::prelude::{
    kind_from_command, program, provider, AgentInfo, AgentSettings, AgentSource, AgentState,
    PaneInfo, TabId, KINDS, SHELLS,
};

/// What a pane is doing, as far as Yinz will say. `Held` is a command pane that
/// exited and is waiting to be re-run or closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentStatus {
    Running,
    Held,
    Exited,
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentStatus::Running => "running",
            AgentStatus::Held => "held",
            AgentStatus::Exited => "exited",
        }
    }
}

/// One terminal pane, cut down to what detection and listing need.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPane {
    pub pane_id: u32,
    pub title: String,
    /// The command with its arguments, as Yinz stringified it. `None` for a shell.
    pub command: Option<String>,
    /// The current folder reported by Yinz.
    pub cwd: Option<String>,
    /// The machine the pane runs on, when it is not this one.
    ///
    /// Part of the pane's identity rather than decoration: `/home/me/work` on
    /// two machines are two different folders, and an agent you are about to
    /// send input to is on one of them specifically.
    #[serde(default)]
    pub host: Option<String>,
    /// The primary checkout whose Bubblewrap environment the pane runs in, when it is in
    /// one. A duplicate or fork of the pane starts in the same environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bubblewrap: Option<String>,
    pub status: AgentStatus,
    /// The stable tab id and tab name this pane sits in. `None` for a session-global
    /// pane, which is in no tab.
    pub tab: Option<(TabId, String)>,
    /// The kind this pane was last seen *running*, kept while the pane lives.
    ///
    /// `command` is the foreground command, so it stops naming the agent the moment
    /// the agent shells out to `git` or runs a tool — and the pane would drop out of
    /// every list until it came back. `agent-service` is the only writer; it latches
    /// this from the command alone and lets it go when the pane closes, is re-run, or
    /// is confirmed back at its prompt. Everyone else reads it off the snapshot, so
    /// no two readers can disagree about what is an agent.
    #[serde(default)]
    pub detected: Option<String>,
    /// Presentation copy of the agent, including applicable OSC status overrides.
    #[serde(default)]
    pub agent: Option<AgentInfo>,
    /// Accepted provider record, without OSC presentation overrides. Used for hook feeds.
    #[serde(default)]
    pub provider_agent: Option<AgentInfo>,
    #[serde(default, skip_serializing_if = "AgentSettings::is_empty")]
    pub settings: AgentSettings,
    /// When the host last accepted a live hook for this pane, in Unix milliseconds.
    /// `None` until a hook arrives; pane updates and screen activity do not advance it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_hook_at_ms: Option<i64>,
}

impl AgentPane {
    /// The folder this pane's work is *identified* by. See [`checkout_location`].
    pub fn checkout_location(&self) -> Option<Location> {
        checkout_location(
            self.host.as_deref(),
            self.agent
                .as_ref()
                .and_then(|agent| agent.cwd.as_deref())
                .filter(|cwd| !cwd.is_empty())
                .or(self.cwd.as_deref()),
        )
    }
}

pub fn checkout_location(host: Option<&str>, cwd: Option<&str>) -> Option<Location> {
    Some(Location::new(host, cwd?))
}

/// The agent kind a pane title names, or `None`.
///
/// A title is free text a program can set to anything, so only the canonical kind
/// counts here, and only as a complete word. Nothing resets a title when the program
/// that set it exits, which is why this is a guess and never a latch.
pub fn kind_from_title(title: &str) -> Option<String> {
    let title = title.to_lowercase();
    title
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
        .find_map(|word| {
            provider::provider(word)
                .filter(|provider| provider.kind == word)
                .map(|provider| provider.kind.clone())
        })
        .or_else(|| {
            title
                .split(|c: char| !c.is_ascii_alphanumeric())
                .find_map(|word| {
                    KINDS
                        .iter()
                        .find(|kind| **kind == word)
                        .map(|kind| (*kind).to_owned())
                })
        })
}

/// The agent kind a pane runs, from its command first and its title second.
pub fn detect_kind(title: &str, command: Option<&str>) -> Option<String> {
    if let Some(kind) = command.and_then(kind_from_command) {
        return Some(kind);
    }
    // A command that names a shell is the pane telling us it is at a prompt, and
    // that outranks a title the last program left behind. Without this a pane
    // that ran `claude` and returned to its shell stayed an agent for as long as
    // it stayed open, because nothing ever rewrites a pane title.
    if command.is_some_and(is_shell) {
        return None;
    }
    kind_from_title(title)
}

/// Whether a command line is a shell sitting at its prompt.
///
/// The first word only, and the same filename-then-stem treatment `kind_of` gives —
/// `/usr/bin/zsh` and `zsh -l` are both a shell, `zsh script.sh` is too, and nothing
/// here is ever matched as a substring.
pub fn is_shell(command: &str) -> bool {
    let first = command.split_whitespace().next().unwrap_or_default();
    let name = program(first).to_lowercase();
    let stem = name.split('.').next().unwrap_or_default();
    // A login shell is spelled `-zsh` in argv, which is not a dash-segment to
    // strip but a marker to ignore.
    let stem = stem.strip_prefix('-').unwrap_or(stem);
    SHELLS.contains(&stem)
}

/// The kind and source of one pane, or `None` when the pane is not an agent.
///
/// Precedence: the manual kind, then what the pane is running now, then what it was
/// last seen running. A user who registered a `codex` pane as `reviewer` said
/// something the command name cannot, so that wins; and what a pane is doing right
/// now beats the memory of what it was doing, so a pane that has become a different
/// agent is reported as the one it is.
///
/// The latch comes last and is the only part that survives a pane shelling out. It
/// is `"auto"` like any other detection — `source` is a contract with the model in
/// `list_json`, and a third value there would earn nothing.
pub fn classify(
    pane: &AgentPane,
    manual: &BTreeMap<u32, String>,
) -> Option<(String, &'static str)> {
    if let Some(kind) = manual.get(&pane.pane_id) {
        return Some((kind.clone(), "manual"));
    }
    // The session's record first: a pane spawned as an agent, or one whose agent has reported,
    // is an agent whatever its foreground command says right now.
    if let Some(agent) = pane.agent.as_ref() {
        return Some((agent.kind.clone(), "auto"));
    }
    detect_kind(&pane.title, pane.command.as_deref())
        .map(|kind| (kind, "auto"))
        .or_else(|| pane.detected.clone().map(|kind| (kind, "auto")))
}

/// Convert a terminal's manifest record, including an explicitly requested hidden pane.
pub fn agent_pane(pane: &PaneInfo, tab: Option<(TabId, String)>) -> AgentPane {
    AgentPane {
        pane_id: pane.id.legacy_parts().0,
        title: pane.title.clone(),
        command: pane.process.terminal_command.clone(),
        // The manifest carries the folder now. It used to say nothing, so
        // the only word on where a pane was came from `CwdChanged` — heard
        // once, and never again by anyone who missed it.
        cwd: pane.process.cwd.clone(),
        host: pane.process.host.clone(),
        bubblewrap: pane
            .process
            .target
            .bubblewrap_root()
            .map(|path| path.display().to_string()),
        // Order matters: a held pane has also exited, and "waiting to be re-run"
        // is the more useful of the two things to say.
        status: if pane.process.is_held {
            AgentStatus::Held
        } else if pane.process.exited {
            AgentStatus::Exited
        } else {
            AgentStatus::Running
        },
        tab,
        // A manifest says nothing about what a pane was running a moment ago.
        // Only the daemon knows that, and it writes it back on afterwards.
        detected: None,
        provider_agent: pane.process.agent.clone(),
        settings: pane.process.agent_settings.clone(),
        agent: pane.process.agent.clone().map(|mut agent| {
            agent.state = pane.process.program_status.agent_state(agent.state);
            // This model is a presentation copy, never the host identity/control record.
            if pane.process.program_status.current.is_some() {
                agent.source = AgentSource::Reported;
            }
            if let Some(record) = &pane.process.program_status.current
                && let Some(msg) = &record.msg
            {
                agent.detail = Some(msg.clone());
                if agent.state == AgentState::Waiting {
                    agent.waiting_on = Some(msg.clone());
                }
            }
            agent
        }),
        last_hook_at_ms: pane.process.last_hook_at_ms,
    }
}

#[cfg(test)]
#[path = "unit/agent_pane.rs"]
mod tests;
