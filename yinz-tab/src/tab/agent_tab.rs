//! The lifecycle of a tab opened for, or holding, agent panes: whether it may be closed once it
//! empties, which agent pane its first layout is waiting for, and where each agent pane's
//! worktree is. The screen drives this state only through the `Tab` methods here.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use crate::panes::PaneId;
use crate::route::NotificationEnd;

use super::Tab;

pub(super) struct AgentTabState {
    /// Unique to this tab, so a delayed launch can tell the tab it was meant for from a later
    /// tab that reused its id.
    pub(super) incarnation: String,
    /// Only this tab owns the strong reference; delayed launches hold weak references.
    pub(super) lifetime: Arc<()>,
    /// Whether the tab may be closed once its last pane goes. Anything the user does with the
    /// tab clears it.
    pub(super) cleanup_allowed: bool,
    /// The initial layout serves a background web move and cannot attach its requester.
    pub(super) background_layout: bool,
    /// Keep an empty default layout alive until its reserved agent pane arrives.
    pub(super) waiting_for_pane: bool,
    /// Set by the screen when it opens this tab for a pane that can arrive after the layout
    /// lands: a launched agent's, or one warped here. Consumed by [`Tab::apply_layout`], which
    /// then holds the layout slot of an absent pane in `reserved_layout_slot`.
    pub(super) layout_slot_expected: bool,
    /// The initial layout's slot for a pane that had not arrived when it landed. The first
    /// content pane to arrive fills it by re-applying the base layout, rather than by splitting
    /// whatever else the layout left on screen (see `fill_reserved_layout_slot`).
    pub(super) reserved_layout_slot: bool,
    pub(super) pending_agent_placements: Vec<(PaneId, NotificationEnd)>,
    /// The worktree each agent pane in this tab runs in.
    pub(super) worktrees: HashMap<PaneId, PathBuf>,
}

impl AgentTabState {
    pub(super) fn new() -> Self {
        AgentTabState {
            incarnation: yinz_bus::agent_launch::new_incarnation(),
            lifetime: Arc::new(()),
            cleanup_allowed: false,
            background_layout: false,
            waiting_for_pane: false,
            layout_slot_expected: false,
            reserved_layout_slot: false,
            pending_agent_placements: vec![],
            worktrees: HashMap::new(),
        }
    }
}

impl Tab {
    pub fn agent_tab_incarnation(&self) -> &str {
        &self.agent_tab.incarnation
    }

    /// A weak handle on this tab's lifetime, for a launch that must later find out whether
    /// this is still the tab it was placed in.
    pub fn agent_tab_lifetime(&self) -> Weak<()> {
        Arc::downgrade(&self.agent_tab.lifetime)
    }

    /// Whether `lifetime` was handed out by this tab, rather than by a closed tab whose id
    /// this one reused.
    pub fn owns_agent_tab_lifetime(&self, lifetime: &Weak<()>) -> bool {
        lifetime.ptr_eq(&Arc::downgrade(&self.agent_tab.lifetime))
    }

    pub fn agent_tab_cleanup_allowed(&self) -> bool {
        self.agent_tab.cleanup_allowed
    }

    pub fn set_agent_tab_cleanup_allowed(&mut self, allowed: bool) {
        self.agent_tab.cleanup_allowed = allowed;
    }

    /// Prepare a tab opened for an agent pane that arrives only after the tab's layout lands:
    /// the layout runs without its requester, the empty tab stays open for the pane, and the
    /// layout holds the pane's slot.
    pub fn reserve_for_late_agent_pane(&mut self) {
        self.agent_tab.background_layout = true;
        self.agent_tab.waiting_for_pane = true;
        self.expect_pane_for_layout_slot();
    }

    /// Hold the layout's slot for the pane this tab was opened for, should the layout land
    /// before the pane arrives.
    pub fn expect_pane_for_layout_slot(&mut self) {
        self.agent_tab.layout_slot_expected = true;
    }

    pub fn is_background_layout(&self) -> bool {
        self.agent_tab.background_layout
    }

    pub fn set_background_layout(&mut self, background_layout: bool) {
        self.agent_tab.background_layout = background_layout;
    }

    pub fn is_waiting_for_agent_pane(&self) -> bool {
        self.agent_tab.waiting_for_pane
    }

    /// Record the worktree of each agent pane in this tab, from `roots` for the whole session.
    pub fn set_agent_worktree_roots(&mut self, roots: &HashMap<PaneId, PathBuf>) {
        self.agent_tab.worktrees = self
            .get_all_pane_ids()
            .into_iter()
            .filter_map(|id| roots.get(&id).cloned().map(|root| (id, root)))
            .collect();
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn agent_worktrees(&self) -> &HashMap<PaneId, PathBuf> {
        &self.agent_tab.worktrees
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn agent_layout_slot_expected(&self) -> bool {
        self.agent_tab.layout_slot_expected
    }
}
