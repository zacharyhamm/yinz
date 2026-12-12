//! Agent-theme tracking: which agent run the pane is in, the palette its output is drawn
//! with, and the theme events the pane owes the server.
//!
//! The tracker only keeps the palettes. Its methods return whether the grid must repaint; the
//! grid then marks its lines, completed text and render flag itself.

use std::rc::{Rc, Weak};

use yinz_types::agent::theme::{AgentThemeEvent, AgentThemeHandoff, AgentThemeLaunch};
use yinz_types::style::Style;

use crate::agent_theme::SourcePalette;

pub(super) struct AgentThemeTracker {
    /// The palette new output is drawn with. Rows keep the palette they were written with.
    pub(super) active: Rc<SourcePalette>,
    /// Every palette rows may still hold, so a theme change can recompile them.
    pub(super) palettes: Vec<Weak<SourcePalette>>,
    /// The agent run the pane is in, and the theme snapshot that run reported.
    pub(super) launch: Option<AgentThemeLaunch>,
    /// The launch id of the latest detection report, kept even while a managed launch takes
    /// precedence, so a late report cannot revive a run that was superseded.
    pub(super) detected_interval: Option<String>,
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
            detected_interval: None,
            pending_updates: vec![],
            history_replay: None,
        }
    }

    pub(super) fn apply_event(&mut self, event: AgentThemeEvent, style: Style) {
        let previous = self.launch.clone();
        event.apply(&mut self.launch);
        if self.launch != previous {
            let snapshot = self.launch.as_ref().map(|a| a.snapshot.clone());
            self.install_palette(snapshot, style);
        }
    }

    /// Returns whether the palettes were recompiled, so the grid must repaint.
    pub(super) fn update_detected(
        &mut self,
        state: Option<yinz_types::agent::theme::DetectedAgentTheme>,
        style: Style,
    ) -> bool {
        use yinz_types::agent::theme::*;
        let previous_interval = self.detected_interval.clone();
        self.detected_interval = state.as_ref().map(|s| s.launch_id.clone());
        let managed = self
            .launch
            .as_ref()
            .is_some_and(|launch| !launch.launch_id.starts_with(DETECTED_LAUNCH_PREFIX));
        if managed {
            return false;
        }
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
        if !state.launch_id.starts_with(DETECTED_LAUNCH_PREFIX)
            || !matches!(state.provider.as_str(), "claude" | "codex")
        {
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
        if same
            && !self
                .launch
                .as_ref()
                .is_some_and(|launch| launch.snapshot.is_detection_pending())
        {
            return false;
        }
        if !same {
            let snapshot = state
                .snapshot
                .clone()
                .unwrap_or_else(|| AgentThemeSnapshot {
                    version: SNAPSHOT_VERSION,
                    provider: state.provider.clone(),
                    provider_version: String::new(),
                    theme: String::new(),
                    provenance: vec![],
                    definitions: vec![],
                    collisions: vec![],
                    availability: Availability::Unavailable(DETECTED_THEME_PENDING.into()),
                });
            self.apply_event(
                AgentThemeEvent {
                    version: EVENT_VERSION,
                    launch_id: state.launch_id.clone(),
                    snapshot: Some(snapshot),
                },
                style,
            );
        } else if let Some(snapshot) = state.snapshot {
            self.active.resolve(snapshot, style);
            if let (Some(launch), Some(snapshot)) = (&mut self.launch, self.active.snapshot()) {
                launch.snapshot = snapshot.clone();
            }
        } else {
            return false;
        }
        if let Some(launch) = &self.launch {
            self.pending_updates.push(AgentThemeEvent {
                version: EVENT_VERSION,
                launch_id: launch.launch_id.clone(),
                snapshot: Some(launch.snapshot.clone()),
            });
        }
        self.recompile(style);
        true
    }

    pub(super) fn install_palette(
        &mut self,
        snapshot: Option<yinz_types::agent::theme::AgentThemeSnapshot>,
        style: Style,
    ) {
        self.active = Rc::new(SourcePalette::new(snapshot, style));
        self.palettes.retain(|p| p.strong_count() > 0);
        self.palettes.push(Rc::downgrade(&self.active));
    }

    pub(super) fn begin_run(&mut self, style: Style) {
        self.detected_interval = None;
        self.launch = None;
        self.install_palette(None, style);
    }

    /// Returns whether the color taught the active palette something, so the grid must
    /// repaint.
    pub(super) fn observe_terminal_color(
        &mut self,
        code: u8,
        rgb: (u8, u8, u8),
        style: Style,
    ) -> bool {
        if self.launch.is_some() && self.active.observe_terminal_color(code, rgb, style) {
            if let (Some(launch), Some(snapshot)) = (&mut self.launch, self.active.snapshot()) {
                launch.snapshot = snapshot.clone();
                self.pending_updates.push(AgentThemeEvent {
                    version: yinz_types::agent::theme::EVENT_VERSION,
                    launch_id: launch.launch_id.clone(),
                    snapshot: Some(launch.snapshot.clone()),
                });
            }
            true
        } else {
            false
        }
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
