//! Instructions that name a headless plugin's pane. Such a plugin has no pane record, so every
//! handler that looks its id up in the tabs would find nothing and, for most of them, end the
//! action as if it had worked. They are settled here, before dispatch: a close by id unloads
//! the plugin, and anything else that needs the pane is refused with the reason, on its
//! completion when it has one and in the log when it does not. Which instructions those are is
//! each one's [`PaneRefs`] profile, in `yinz_bus::screen_profile`.
use super::{Screen, ScreenInstruction};
use crate::panes::PaneId;
use crate::plugins::PluginId;
use crate::route::NotificationEnd;
use yinz_bus::screen::PaneRefs;

impl Screen {
    /// Whether `pane_id` was a pane once and has since been closed, or names a plugin the
    /// plugin thread has unloaded: closing it again has nothing left to do.
    pub(super) fn pane_is_gone(&self, pane_id: PaneId) -> bool {
        self.core.destroyed_panes.contains(&pane_id)
            || matches!(pane_id, PaneId::Plugin(plugin_id) if self.core.unloaded_plugins.contains(&plugin_id))
    }

    /// The headless plugin whose pane `pane_id` names, if it names one. An id a tab still holds
    /// as a pane (a pane tabs container's blank slot) names that pane, not the plugin.
    fn headless_plugin(&self, pane_id: PaneId) -> Option<PluginId> {
        match pane_id {
            PaneId::Plugin(plugin_id)
                if self.core.paneless_plugins.contains_key(&plugin_id)
                    && !self.holds_pane_record(plugin_id) =>
            {
                Some(plugin_id)
            },
            _ => None,
        }
    }

    fn first_headless_plugin(
        &self,
        pane_ids: impl IntoIterator<Item = PaneId>,
    ) -> Option<PluginId> {
        pane_ids
            .into_iter()
            .find_map(|pane_id| self.headless_plugin(pane_id))
    }

    /// Answers `completion` with why `plugin_id` has no pane to act on. The answer goes out
    /// when the instruction that holds the completion drops.
    fn refuse_for_headless(&self, plugin_id: PluginId, completion: Option<&mut NotificationEnd>) {
        let error = self
            .headless_plugin_error(plugin_id)
            .unwrap_or_else(|| format!("plugin {plugin_id} has no pane"));
        log::warn!("{error}");
        if let Some(completion) = completion {
            completion.set_exit_status(1);
            completion.set_error_message(error);
        }
    }

    /// Settles `event` when it names a headless plugin's pane, returning `None`; any other
    /// instruction comes back for dispatch. Which panes an instruction names, and how each is
    /// settled, is its [`PaneRefs`] profile.
    pub(super) fn settle_headless_target(
        &mut self,
        mut event: ScreenInstruction,
    ) -> Option<ScreenInstruction> {
        match event.profile().panes {
            // Closing a headless plugin, or one still resolving its repository, unloads it; the
            // plugin thread reports the unload with `PluginUnloaded`, and the action is done
            // once it is asked for.
            PaneRefs::UnloadOnClose(PaneId::Plugin(plugin_id))
                if self.closes_by_unloading(plugin_id) =>
            {
                self.unload_paneless_plugin(plugin_id);
                return None;
            },
            PaneRefs::One { pane, completion } => {
                if let Some(plugin_id) = self.headless_plugin(pane) {
                    self.refuse_for_headless(plugin_id, completion);
                    return None;
                }
            },
            PaneRefs::Any { panes, completion } => {
                if let Some(plugin_id) = self.first_headless_plugin(panes) {
                    self.refuse_for_headless(plugin_id, completion);
                    return None;
                }
            },
            PaneRefs::Retain(pane_ids) => self.retain_without_headless(pane_ids),
            PaneRefs::DropIfHeadless(pane) if self.headless_plugin(pane).is_some() => return None,
            PaneRefs::UnloadOnClose(_)
            | PaneRefs::DropIfHeadless(_)
            | PaneRefs::SelfSettled
            | PaneRefs::None => {},
        }
        Some(event)
    }

    fn retain_without_headless(&self, pane_ids: &mut Vec<PaneId>) {
        pane_ids.retain(|pane_id| match self.headless_plugin(*pane_id) {
            Some(plugin_id) => {
                self.refuse_for_headless(plugin_id, None);
                false
            },
            None => true,
        });
    }
}
