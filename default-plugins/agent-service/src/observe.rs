use crate::state::{activity_candidate, location_change, normalized};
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
    Hook(AgentEvent),
}

impl Observation {
    fn pane(&self) -> TerminalId {
        match self {
            Self::Command { pane, .. }
            | Self::CommandLookup { pane, .. }
            | Self::Cwd { pane, .. } => *pane,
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
            self.pty_cwds.insert(pane.get(), normalized(cwd));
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
            Observation::Cwd { cwd, .. } => {
                if let Some(pane) = self.pane_mut(id) {
                    let cwd = normalized(cwd);
                    update_pane_cwd(pane, cwd.clone(), effects);
                    self.pty_cwds.insert(id, cwd);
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
        if hook.archive_only()
            || hook.hook_event_name() != event.hook
            || event.session_id.as_deref() != Some(hook.session_id())
            || hook.session_id().is_empty()
        {
            return;
        }

        let id = event.pane_id.get();
        let session_end = event.hook == agents::HOOK_SESSION_END;
        let Some(pane) = self
            .view
            .panes
            .iter()
            .flatten()
            .chain(self.view.suppressed_panes.iter().filter(|_| session_end))
            .find(|pane| pane.pane_id == id && pane.status == AgentStatus::Running)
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

        if session_end {
            if self
                .view
                .hooks
                .get(&id)
                .is_some_and(|feed| feed.session_id == hook.session_id())
            {
                self.clear_feed(id);
            }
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
                let previous_wait = self.view.hooks.get(&id).filter(|old| {
                    old.session_id == hook.session_id() && old.phase == HookPhase::Waiting
                });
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
        if let Some(pane) = self.pane_mut(id) {
            pane.detected = Some(event.kind);
            if let Some(cwd) = hook.cwd() {
                update_pane_cwd(pane, normalized(cwd.to_owned()), effects);
            }
        }
        self.pending_release.remove(&id);
        self.set_feed(id, feed, true);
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
        let interval = elapsed.get().max(5000);
        let window = interval.saturating_add(interval / 2);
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

fn update_pane_cwd(pane: &mut AgentPane, cwd: String, effects: &mut Effects) {
    let previous = pane.clone();
    pane.cwd = Some(cwd);
    if let Some(change) = location_change(pane, Some(&previous)) {
        effects.panes.push((TerminalId::new(pane.pane_id), change));
    }
}

fn pane_text(reading: &PaneContents) -> String {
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
mod tests;
