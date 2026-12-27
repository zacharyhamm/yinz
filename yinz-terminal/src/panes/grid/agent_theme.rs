//! Agent-theme tracking: which agent run the pane is in, the palette its output is drawn
//! with, and the theme events the pane owes the server.
//!
//! The tracker only keeps the palettes. Its methods return whether the grid must repaint; the
//! grid then marks its lines, completed text and render flag itself.

use std::collections::VecDeque;
use std::rc::{Rc, Weak};

use yinz_types::agent::theme::*;
use yinz_types::style::Style;

use crate::agent_theme::SourcePalette;

// At the event size limit, 16 suspended jobs account for up to 2 MiB
// of source events. Older rows still hold their own palettes.
pub(super) const MAX_PAUSED_THEMES: usize = 16;

pub(super) struct AgentThemeTracker {
    /// The palette new output is drawn with. Rows keep the palette they were written with.
    pub(super) active: Rc<SourcePalette>,
    /// Every palette rows may still hold, so a theme change can recompile them.
    pub(super) palettes: Vec<Weak<SourcePalette>>,
    /// The agent run the pane is in, and the theme snapshot that run reported.
    pub(super) launch: Option<AgentThemeLaunch>,
    // Retain ownership of pre-stop cells, without giving it to shell output.
    pub(super) paused: Vec<(AgentThemeLaunch, Rc<SourcePalette>)>,
    // Set only for the next complete, validated OSC 10/11 dispatch.
    pub(super) paused_query: Option<String>,
    // Only retained cells keep these pending palettes alive. A matching
    // supervisor reply can fill them without restoring launch ownership.
    ended_pending: VecDeque<(String, Weak<SourcePalette>)>,
    /// Most recent direct interval installed or superseded by a managed launch.
    /// A later report for that same ID cannot revive a displaced run.
    pub(super) detected_interval: Option<String>,
    // A new foreground observation can overtake a managed end in the scroll queue.
    pub(super) deferred_detection: Option<DetectedAgentTheme>,
    /// Theme events to report to the server, oldest first.
    pub(super) pending_updates: Vec<AgentThemeEvent>,
    /// The handoff and palettes of a history replay in progress.
    pub(super) history_replay: Option<(AgentThemeHandoff, Vec<Rc<SourcePalette>>)>,
}

impl AgentThemeTracker {
    pub(super) fn new(style: Style) -> Self {
        AgentThemeTracker {
            active: Rc::new(SourcePalette::new(None, style)),
            palettes: vec![],
            launch: None,
            paused: vec![],
            paused_query: None,
            ended_pending: VecDeque::new(),
            detected_interval: None,
            deferred_detection: None,
            pending_updates: vec![],
            history_replay: None,
        }
    }

    pub(super) fn pause(&mut self, id: &str, style: Style) {
        if let Some(launch) = self.launch.take_if(|launch| launch.launch_id == id) {
            if self.paused.len() == MAX_PAUSED_THEMES {
                self.paused.remove(0);
            }
            self.paused.push((launch, self.active.clone()));
            self.deferred_detection = None;
            self.install_palette(None, style);
        }
    }

    fn remember_ended(&mut self, id: &str, palette: Weak<SourcePalette>) {
        // Match the supervisor's completed-reply window.
        if self.ended_pending.len() == 16 {
            self.ended_pending.pop_front();
        }
        self.ended_pending.push_back((id.to_owned(), palette));
    }

    /// Start and end travel in the byte stream. Only the first matching resolution
    /// may fill a pending palette, including cells drawn before the reply.
    pub(super) fn apply_event(&mut self, event: AgentThemeEvent, style: Style) -> bool {
        if !event.valid() {
            return false;
        }
        if let (Some(active), Some(snapshot)) = (&self.launch, &event.snapshot)
            && active.launch_id == event.launch_id
        {
            return self.resolve_pending(&event.launch_id, snapshot.clone(), style);
        }
        if event.snapshot.is_none()
            && let Some(index) = self
                .paused
                .iter()
                .position(|(a, _)| a.launch_id == event.launch_id)
        {
            let (launch, palette) = self.paused.remove(index);
            if launch.snapshot.is_detection_pending() {
                self.remember_ended(&event.launch_id, Rc::downgrade(&palette));
            }
            self.pending_updates.push(event);
            return false;
        }
        let previous = self.launch.as_ref().map(|a| a.launch_id.clone());
        event.apply(&mut self.launch);
        if self.launch.as_ref().map(|a| &a.launch_id) != previous.as_ref() {
            if let Some(launch_id) = previous.filter(|id| !id.starts_with(DETECTED_LAUNCH_PREFIX))
                && self
                    .active
                    .snapshot()
                    .is_some_and(|s| s.is_detection_pending())
            {
                if event.snapshot.is_none() {
                    self.remember_ended(&launch_id, Rc::downgrade(&self.active));
                }
                self.pending_updates.push(AgentThemeEvent {
                    version: EVENT_VERSION,
                    launch_id,
                    snapshot: None,
                });
            }
            if let Some(index) = self.paused.iter().position(|(paused, _)| {
                self.launch
                    .as_ref()
                    .is_some_and(|a| a.launch_id == paused.launch_id)
            }) {
                let (launch, palette) = self.paused.remove(index);
                self.launch = Some(launch);
                self.active = palette;
            } else {
                let snapshot = self.launch.as_ref().map(|a| a.snapshot.clone());
                self.install_palette(snapshot, style);
            }
            self.request_pending_theme();
            if let Some(next) = self.deferred_detection.take() {
                if self.launch.is_none() {
                    return self.update_detected(Some(next), style);
                }
                // Another managed start superseded the waiting interval.
                self.detected_interval = Some(next.launch_id);
            }
        }
        false
    }

    /// Subscribe after installing the palette, including after transfer.
    /// The reply can only reach a grid that already owns this output.
    pub(super) fn request_pending_theme(&mut self) {
        if let Some(launch) = &self.launch
            && !launch.launch_id.starts_with(DETECTED_LAUNCH_PREFIX)
            && launch.snapshot.is_detection_pending()
        {
            self.pending_updates.push(AgentThemeEvent {
                version: EVENT_VERSION,
                launch_id: launch.launch_id.clone(),
                snapshot: Some(launch.snapshot.clone()),
            });
        }
    }

    pub(super) fn resolve_live(
        &mut self,
        id: &str,
        snapshot: AgentThemeSnapshot,
        style: Style,
    ) -> bool {
        if self.launch.as_ref().is_some_and(|a| a.launch_id == id)
            || self.paused.iter().any(|(a, _)| a.launch_id == id)
        {
            self.resolve_pending(id, snapshot, style)
        } else {
            false
        }
    }

    fn resolve_pending(&mut self, id: &str, snapshot: AgentThemeSnapshot, style: Style) -> bool {
        let matches_pending = |pending: &AgentThemeSnapshot| {
            pending.is_detection_pending()
                && !snapshot.is_detection_pending()
                && pending.provider == snapshot.provider
                && pending.version == snapshot.version
        };
        let (launch, palette) = if let Some(launch) = &mut self.launch
            && launch.launch_id == id
        {
            (launch, &self.active)
        } else if let Some((launch, palette)) =
            self.paused.iter_mut().find(|(a, _)| a.launch_id == id)
        {
            (launch, &*palette)
        } else {
            let Some(index) = self.ended_pending.iter().position(|(ended, _)| ended == id) else {
                return false;
            };
            let Some(palette) = self.ended_pending[index].1.upgrade() else {
                self.ended_pending.remove(index);
                return false;
            };
            if !palette.snapshot().as_deref().is_some_and(matches_pending) {
                return false;
            }
            self.ended_pending.remove(index);
            palette.resolve(snapshot, style);
            return true;
        };
        if !matches_pending(&launch.snapshot) {
            return false;
        }
        palette.resolve(snapshot, style);
        if let Some(snapshot) = palette.snapshot() {
            launch.snapshot = snapshot.clone();
            self.pending_updates.push(AgentThemeEvent {
                version: EVENT_VERSION,
                launch_id: launch.launch_id.clone(),
                snapshot: Some(launch.snapshot.clone()),
            });
        }
        true
    }

    /// Returns whether the palettes were recompiled, so the grid must repaint.
    pub(super) fn update_detected(
        &mut self,
        state: Option<DetectedAgentTheme>,
        style: Style,
    ) -> bool {
        if let Some(reply) = &state
            && !reply.launch_id.starts_with(DETECTED_LAUNCH_PREFIX)
        {
            return reply.snapshot.as_ref().is_some_and(|snapshot| {
                self.resolve_pending(&reply.launch_id, snapshot.clone(), style)
            });
        }
        let managed = self
            .launch
            .as_ref()
            .is_some_and(|launch| !launch.launch_id.starts_with(DETECTED_LAUNCH_PREFIX));
        if managed {
            // Keep the ID displaced by the managed start in detected_interval.
            // A later, distinct interval may already have resolved by the time
            // parsing catches up. An empty poll withdraws that observation.
            if state.is_none() {
                if let Some(withdrawn) = self.deferred_detection.take() {
                    self.detected_interval = Some(withdrawn.launch_id);
                }
            } else if let Some(next) = state
                && self.detected_interval.as_ref() != Some(&next.launch_id)
                && matches!(next.provider.as_str(), "claude" | "codex")
            {
                self.deferred_detection = Some(next);
            }
            return false;
        }
        let previous_interval = self.detected_interval.clone();
        self.detected_interval = state.as_ref().map(|s| s.launch_id.clone());
        let Some(state) = state else {
            if let Some(launch) = self
                .launch
                .clone()
                .filter(|a| a.launch_id.starts_with(DETECTED_LAUNCH_PREFIX))
            {
                let event = AgentThemeEvent {
                    version: EVENT_VERSION,
                    launch_id: launch.launch_id,
                    snapshot: None,
                };
                self.apply_event(event.clone(), style);
                self.pending_updates.push(event);
            }
            return false;
        };
        if !matches!(state.provider.as_str(), "claude" | "codex") {
            return false;
        }
        let same = self
            .launch
            .as_ref()
            .is_some_and(|a| a.launch_id == state.launch_id);
        // A managed launch took precedence over this interval. Its eventual end
        // must not let a delayed detection result reactivate that same run.
        if !same && previous_interval.as_ref() == Some(&state.launch_id) {
            return false;
        }
        if same {
            return state
                .snapshot
                .is_some_and(|snapshot| self.resolve_pending(&state.launch_id, snapshot, style));
        }
        self.apply_event(
            AgentThemeEvent {
                version: EVENT_VERSION,
                launch_id: state.launch_id,
                snapshot: Some(
                    state
                        .snapshot
                        .unwrap_or_else(|| AgentThemeSnapshot::pending(&state.provider)),
                ),
            },
            style,
        );
        if let Some(launch) = &self.launch {
            self.pending_updates.push(AgentThemeEvent {
                version: EVENT_VERSION,
                launch_id: launch.launch_id.clone(),
                snapshot: Some(launch.snapshot.clone()),
            });
        }
        true
    }

    pub(super) fn install_palette(&mut self, snapshot: Option<AgentThemeSnapshot>, style: Style) {
        self.active = Rc::new(SourcePalette::new(snapshot, style));
        self.palettes.retain(|p| p.strong_count() > 0);
        self.palettes.push(Rc::downgrade(&self.active));
    }

    pub(super) fn begin_run(&mut self, style: Style) {
        self.detected_interval = None;
        self.deferred_detection = None;
        self.paused.clear();
        self.ended_pending.clear();
        self.launch = None;
        self.install_palette(None, style);
    }

    /// Record the answer on the launch that began the query, even if it
    /// finished the query in the background.
    pub(super) fn observe_terminal_color(
        &mut self,
        code: u8,
        rgb: (u8, u8, u8),
        style: Style,
    ) -> bool {
        let owner = if let Some(id) = &self.paused_query {
            self.paused
                .iter_mut()
                .find(|(a, _)| &a.launch_id == id)
                .map(|(launch, palette)| (launch, &*palette))
        } else {
            self.launch.as_mut().map(|launch| (launch, &self.active))
        };
        let Some((launch, palette)) = owner else {
            return false;
        };
        if !palette.observe_terminal_color(code, rgb, style) {
            return false;
        }
        if let Some(snapshot) = palette.snapshot() {
            launch.snapshot = snapshot.clone();
            self.pending_updates.push(AgentThemeEvent {
                version: EVENT_VERSION,
                launch_id: launch.launch_id.clone(),
                snapshot: Some(launch.snapshot.clone()),
            });
        }
        true
    }

    /// Recompile every live palette against `style`. The grid must repaint afterwards.
    pub(super) fn recompile(&mut self, style: Style) {
        self.active.recompile(style);
        self.palettes.retain(|palette| {
            if let Some(palette) = palette.upgrade() {
                palette.recompile(style);
                true
            } else {
                false
            }
        });
    }
}
