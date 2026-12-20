use crate::state::{activity_candidate, location_change, normalized, Checkout};
use crate::{Effects, PaneChange, State};
use agent_proto::{
    agents::{self, AgentPane, AgentStatus, HookFeed, HookPhase, Sample},
    wire::{AgentEvent, AgentHook},
};
use std::collections::BTreeMap;
use yinz_tile::prelude::*;

pub enum Observation {
    Command {
        pane: TerminalId,
        argv: Vec<String>,
        is_foreground: bool,
    },
    /// A fresh lookup. Failed and empty lookups supply no evidence for release.
    CommandLookup {
        pane: TerminalId,
        argv: Option<Vec<String>>,
    },
    Cwd {
        pane: TerminalId,
        cwd: String,
    },
    /// A fresh CWD sample for a replacement already recognized by the state.
    /// The caller verifies the incarnation and delivers equal paths as well as changed ones.
    ReplacementCwd {
        pane: TerminalId,
        cwd: String,
    },
    Hook(AgentEvent),
}

impl Observation {
    pub(crate) fn pane(&self) -> TerminalId {
        match self {
            Self::Command { pane, .. }
            | Self::CommandLookup { pane, .. }
            | Self::Cwd { pane, .. }
            | Self::ReplacementCwd { pane, .. } => *pane,
            Self::Hook(event) => event.pane_id,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct WaitingNotification {
    pub pane: TerminalId,
    pub text: String,
}

pub(crate) struct PendingWait {
    pub(crate) conversation: String,
    pub(crate) matched: bool,
}

impl State {
    pub fn observe_event(&mut self, input: Observation) -> Effects {
        let mut effects = Effects::default();
        let first_view = self.view.panes.is_none();
        if self.is_settling() {
            if self.live_terminals().contains(&input.pane().get())
                || (first_view
                    && matches!(input, Observation::Command { .. } | Observation::Cwd { .. }))
            {
                self.pending_observations.push(input);
            }
        } else if first_view && let Observation::Cwd { pane, cwd } = input {
            // Keep PTY CWDs received before a screen report to replay against.
            self.checkouts
                .entry(pane.get())
                .or_default()
                .observe_pty(normalized(cwd));
        } else {
            self.apply_observation(input, &mut effects);
            self.deliver_waits(&mut effects);
        }
        effects
    }

    pub(crate) fn apply_observation(&mut self, input: Observation, effects: &mut Effects) {
        let id = input.pane().get();
        match input {
            Observation::Command {
                argv,
                is_foreground,
                ..
            } => {
                let command = (!argv.is_empty()).then(|| argv.join(" "));
                if let Some(pane) = self.pane_mut(id) {
                    let latched = pane.detected.is_some();
                    pane.command.clone_from(&command);
                    let kind = provider::with_snapshot(&self.providers, || {
                        command.as_deref().and_then(agents::kind_from_command)
                    });
                    if kind.is_none() && latched && !is_foreground {
                        self.pending_release.insert(id);
                    }
                    self.commands.insert(id, command);
                } else if self.view.panes.is_none() {
                    self.commands.insert(id, command);
                }
            },
            Observation::CommandLookup { pane, argv } => {
                if let Some(argv) = argv.filter(|argv| !argv.is_empty()) {
                    let command = argv.join(" ");
                    let kind = provider::with_snapshot(&self.providers, || {
                        agents::kind_from_command(&command)
                    });
                    let release = self.pending_release.remove(&id) && kind.is_none();
                    if let Some(current) = self.pane_mut(id) {
                        current.command = Some(command.clone());
                        if release {
                            current.detected = None;
                        }
                        self.commands.insert(id, Some(command));
                        if release {
                            self.forget_observations(id);
                            effects.panes.push((pane, PaneChange::CommandReleased));
                        }
                    }
                }
            },
            Observation::Cwd { cwd, .. } | Observation::ReplacementCwd { cwd, .. } => {
                if let Some(pane) = self.pane_mut(id) {
                    let cwd = normalized(cwd);
                    update_pane_cwd(pane, Some(cwd.clone()), effects);
                    self.checkouts.entry(id).or_default().observe_pty(cwd);
                }
            },
            Observation::Hook(event) => self.hook(event, effects),
        }
        self.update_classification();
    }

    fn hook(&mut self, event: AgentEvent, effects: &mut Effects) {
        let Ok(hook) = serde_json::from_str::<AgentHook>(&event.raw) else {
            return;
        };
        if hook.archive_only() {
            return;
        }
        if hook.hook_event_name() == agents::HOOK_SESSION_END {
            // The pane report that precedes this event can already have cleared the feed, so no
            // check below may decide whether the prompt is forgotten.
            effects.panes.push((
                event.pane_id,
                PaneChange::Prompt {
                    conversation: hook.session_id().to_owned(),
                    submitted: None,
                },
            ));
        }
        if hook.hook_event_name() != event.hook
            || event.session_id.as_deref() != Some(hook.session_id())
            || hook.session_id().is_empty()
        {
            return;
        }

        let id = event.pane_id.get();
        let session_end = event.hook == agents::HOOK_SESSION_END;
        let Some((pane, visible)) = self
            .view
            .panes
            .iter()
            .flatten()
            .map(|pane| (pane, true))
            .chain(self.view.suppressed_panes.iter().map(|pane| (pane, false)))
            .find(|(pane, _)| pane.pane_id == id && pane.status == AgentStatus::Running)
        else {
            return;
        };
        let raw = pane.provider_agent.as_ref();
        if raw.is_some_and(|agent| {
            agent.kind != event.kind
                || agent
                    .session_id
                    .as_deref()
                    .is_some_and(|session| session != hook.session_id())
                || agent.state == AgentState::Exited
        }) {
            return;
        }

        let matching_feed = self
            .view
            .hooks
            .get(&id)
            .filter(|feed| feed.session_id == hook.session_id());
        if session_end {
            if matching_feed.is_some() {
                self.clear_feed(id);
                let cwd = self.checkouts.get(&id).and_then(Checkout::current);
                if let Some(pane) = self.pane_mut(id) {
                    update_pane_cwd(pane, cwd, effects);
                }
            }
            return;
        }
        if !visible
            && (matching_feed.is_none()
                || (raw.is_none() && pane.detected.as_deref() != Some(event.kind.as_str())))
        {
            return;
        }
        let Some(phase) =
            provider::with_snapshot(&self.providers, || agents::hook_phase(&event.kind, &hook))
        else {
            return;
        };
        let feed = raw
            .filter(|agent| agent.session_id.as_deref() == Some(hook.session_id()))
            .and_then(HookFeed::from_agent)
            .unwrap_or_else(|| {
                let previous_wait = matching_feed.filter(|old| old.phase == HookPhase::Waiting);
                let waiting_on = if phase == HookPhase::Waiting {
                    previous_wait
                        .filter(|_| event.hook == "Notification")
                        .and_then(|old| old.waiting_on.clone())
                        .or_else(|| agents::waiting_detail(&hook))
                } else {
                    None
                };
                HookFeed {
                    phase,
                    detail: agents::hook_detail_for(&event.kind, &hook),
                    waiting_on,
                    session_id: hook.session_id().to_owned(),
                    cwd: hook.cwd().map(str::to_owned),
                }
            });
        self.set_feed(id, feed, visible);
        if event.hook == "UserPromptSubmit" {
            effects.panes.push((
                event.pane_id,
                PaneChange::Prompt {
                    conversation: hook.session_id().to_owned(),
                    submitted: hook
                        .prompt_text()
                        .map(|text| agents::submitted_prompt(text).trim().to_owned())
                        .filter(|text| !text.is_empty()),
                },
            ));
        }
        let checkout = self.checkouts.entry(id).or_default();
        if let Some(cwd) = hook.cwd() {
            checkout.hook = Some(normalized(cwd.to_owned()));
        }
        let cwd = checkout.current();
        if let Some(pane) = self.pane_mut(id) {
            pane.detected = Some(event.kind);
            update_pane_cwd(pane, cwd, effects);
        }
        self.pending_release.remove(&id);
    }

    /// Sample eligible panes at the supplied poll interval. Missing readings are unavailable.
    /// The returned proposal carries the raw record the host must compare before applying it.
    pub fn sample_activity(
        &mut self,
        readings: &BTreeMap<TerminalId, PaneContents>,
        elapsed: ElapsedMillis,
    ) -> Vec<PluginCommand> {
        if self.is_settling() {
            return Vec::new();
        }
        let window = activity_window(elapsed);
        let mut proposals = Vec::new();
        provider::with_snapshot(&self.providers, || {
            for pane in self
                .view
                .panes
                .iter()
                .flatten()
                .filter(|pane| activity_candidate(pane, &self.view.manual_kinds))
            {
                let id = pane.pane_id;
                let terminal = TerminalId::new(id);
                let text = readings
                    .get(&terminal)
                    .filter(|reading| !reading.is_scrolled)
                    .and_then(|reading| {
                        let text = pane_text(reading);
                        let stale = reading
                            .last_output_ms_ago
                            .is_none_or(|ago| ago.get() > window);
                        let changed = agents::activity_hash(&self.view.activity, id)
                            .is_some_and(|hash| hash != agents::fingerprint(&text));
                        (!(stale && changed)).then_some(text)
                    });
                agents::observe(
                    &mut self.view.activity,
                    id,
                    text.as_deref().map_or(Sample::Unusable, Sample::Text),
                );
                if let Some((_, polls)) = self.view.activity.get(&id)
                    && let Some(raw) = pane
                        .provider_agent
                        .as_ref()
                        .filter(|raw| raw.source != AgentSource::Reported)
                {
                    let state = if *polls == 0 {
                        AgentState::Busy
                    } else {
                        AgentState::Idle
                    };
                    if state != raw.state {
                        proposals.push(PluginCommand::SetPaneAgentActivity {
                            pane_id: PaneId::Terminal(terminal),
                            expected: raw.clone(),
                            state,
                        });
                    }
                }
            }
        });
        proposals
    }
}

fn update_pane_cwd(pane: &mut AgentPane, cwd: Option<String>, effects: &mut Effects) {
    let previous = pane.clone();
    pane.cwd = cwd;
    if let Some(change) = location_change(pane, Some(&previous)) {
        effects.panes.push((TerminalId::new(pane.pane_id), change));
    }
}

/// How recent output must be to explain a changed screen, for a poll interval in milliseconds.
pub(crate) fn activity_window(elapsed: ElapsedMillis) -> u64 {
    let interval = elapsed.get().max(5000);
    interval.saturating_add(interval / 2)
}

pub(crate) fn pane_text(reading: &PaneContents) -> String {
    let mut lines: Vec<_> = reading
        .lines_above_viewport
        .iter()
        .chain(&reading.viewport)
        .chain(&reading.lines_below_viewport)
        .map(String::as_str)
        .collect();
    lines.truncate(
        lines
            .iter()
            .rposition(|line| !line.trim().is_empty())
            .map_or(0, |i| i + 1),
    );
    if lines.is_empty() {
        "(pane is empty)".to_owned()
    } else {
        lines.join("\n")
    }
}

#[cfg(test)]
#[path = "unit/observe.rs"]
pub(crate) mod tests;
