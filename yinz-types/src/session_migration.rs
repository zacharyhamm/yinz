//! Versioned whole-session handoff. Release names do not define this contract.
use crate::{
    data::WarpedTab,
    internal_ids::{ClientId, SessionName, TabId},
    pane_id::PaneId,
};
use serde::{Deserialize, Serialize};

pub const SESSION_MIGRATION_FORMAT: u32 = 3;

/// Preparation is polled while the screen and PTY threads continue processing
/// completions. Busy work is progress, never a string error or a retry budget.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum MigrationPreparation {
    Waiting(Vec<PreparationWork>),
    Ready(SessionMigrationInventory),
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum PreparationWork {
    PaneTransfer,
    Layout,
    PluginLoad,
    TerminalPlacement,
    HostReply,
    WatcherDisconnect,
}

/// Why a session refuses its transfer while plugins load, before it names them.
pub const PLUGINS_STILL_LOADING: &str = "plugins are still loading; retry after that finishes";

impl PreparationWork {
    pub fn description(self) -> &'static str {
        match self {
            Self::PaneTransfer => "pane transfers",
            Self::Layout => "layout application",
            Self::PluginLoad => "plugin loading",
            Self::TerminalPlacement => "terminal startup and placement",
            Self::HostReply => "terminal host replies",
            Self::WatcherDisconnect => "watcher disconnection",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClientFocus {
    pub client_id: ClientId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_generation: Option<crate::render_negotiation::AttachmentGeneration>,
    pub tab_id: Option<TabId>,
    pub pane_id: Option<PaneId>,
    pub tab_history: Vec<TabId>,
    pub pane_history: Vec<PaneId>,
    pub mode_info: crate::data::ModeInfo,
    pub marked_panes: Vec<PaneId>,
}

impl ClientFocus {
    /// Only meaningful when replaying in the original server instance.
    pub fn source_attachment(&self) -> ClientId {
        self.source_generation.map_or(self.client_id, |generation| {
            ClientId::for_attachment(self.client_id.get(), generation)
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TabInventory {
    pub tab_id: TabId,
    pub title: String,
    /// Layout slot order, including plugin and hidden companion slots.
    pub panes: Vec<PaneId>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionMigrationInventory {
    pub format: u32,
    pub session_name: SessionName,
    pub instance_id: String,
    pub tabs: Vec<TabInventory>,
    pub clients: Vec<ClientFocus>,
    pub remote_hosts: Vec<String>,
    pub global_last_active_tab: TabId,
    pub tab_group_preferences: Vec<(u32, Option<TabId>)>,
    pub paneless_plugins: Vec<crate::input::layout::RunPluginOrAlias>,
    /// The session's screen size when it was frozen. A replacement server starts at this size
    /// rather than at its source's startup size, which no client resize ever updated. Absent
    /// from older sources, whose replacements fall back to the startup size.
    #[serde(default)]
    pub display_size: Option<crate::pane_size::Size>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MigrationTab {
    pub source_tab_id: TabId,
    pub slots: Vec<PaneId>,
    pub payload: WarpedTab,
    /// Versioned terminal state keyed by original pane identity. Kept outside
    /// ordinary warp payloads so old peers never receive an unsupported format.
    pub terminal_states: Vec<(PaneId, serde_json::Value)>,
    /// Local supervisor attachment consumes its detached output ring. Retain
    /// those bytes until commit so rollback can replay them from the original
    /// emulator snapshot even after multiple failed destination attempts.
    pub local_replay: Vec<(PaneId, Vec<u8>)>,
    pub state: TabState,
}

impl MigrationTab {
    pub fn has_pane_metadata(&self) -> Result<bool, &'static str> {
        use crate::input::layout::{layout_metadata_bytes, layout_slot_metadata_bytes};
        if layout_metadata_bytes(&self.payload.tiled_layout, &self.payload.floating_layout)? != 0 {
            return Ok(true);
        }
        for (variants, _) in &self.state.swap.tiled {
            for (_, layout) in variants {
                if layout_metadata_bytes(layout, &[])? != 0 {
                    return Ok(true);
                }
            }
        }
        for (variants, _) in &self.state.swap.floating {
            for (_, panes) in variants {
                for pane in panes {
                    if layout_slot_metadata_bytes(&pane.metadata, pane.pane_tabs.as_ref())? != 0 {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum MigrationPhase {
    Prepared,
    Releasing,
    Released,
    Adopting,
    Adopted,
    Recovery,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionMigrationSnapshot {
    pub format: u32,
    pub operation: String,
    pub inventory: SessionMigrationInventory,
    pub phase: MigrationPhase,
    pub tabs: Vec<MigrationTab>,
    /// Acknowledged ownership changes. Absent entries are never assumed adopted.
    pub mapping: SessionMigrationMap,
    pub errors: Vec<String>,
    pub ownership: Vec<(PaneId, MigrationOwnership)>,
    /// What runs each terminal, so that a recovery can tell whether anything is left of it.
    /// Absent from the snapshots of v0.1.3 and earlier. A terminal without an entry is unknown.
    #[serde(default)]
    pub terminals: Vec<(PaneId, TerminalOwner)>,
}

/// Where the program of a terminal runs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum TerminalOwner {
    /// Its command has ended and only its output is kept.
    Held,
    /// On another host, which only its broker can speak for.
    Remote,
    Supervisor {
        pid: u32,
        /// `None` if it could not be read. The pid alone cannot be told from a reused one.
        #[serde(default)]
        incarnation: Option<ProcessIncarnation>,
    },
}

/// Tells a process from every other one that had or will have its pid.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProcessIncarnation {
    /// When it started, in the unit of the operating system. Not a timestamp.
    pub started: u64,
    /// The boot that `started` counts from, on Linux.
    #[serde(default)]
    pub boot: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum MigrationOwnership {
    Source,
    Releasing,
    Released,
    Adopting,
    Destination {
        terminal_id: crate::internal_ids::TerminalId,
    },
    Uncertain,
}

impl SessionMigrationSnapshot {
    pub fn record_ownership(&mut self, pane: PaneId, owner: MigrationOwnership) {
        if let Some((_, current)) = self.ownership.iter_mut().find(|(id, _)| *id == pane) {
            *current = owner;
        } else {
            self.ownership.push((pane, owner));
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionMigrationMap {
    pub tabs: Vec<(TabId, TabId)>,
    pub panes: Vec<(PaneId, PaneId)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TabState {
    pub previous_name: String,
    pub default_name: String,
    pub previous_user_named: bool,
    pub synchronize: bool,
    pub auto_layout: bool,
    pub focus_pane: Option<PaneId>,
    pub departed_focus: [Option<PaneId>; 3],
    pub fullscreen: Option<PaneId>,
    pub fullscreen_covers_ui: bool,
    pub agent_worktrees: Vec<(PaneId, std::path::PathBuf)>,
    pub swap: SwapState,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SwapState {
    // Map keys contain payloads (ExactPanes), so use arrays on the JSON wire.
    pub tiled: SwapVariants<crate::input::layout::TiledPaneLayout>,
    pub floating: SwapVariants<Vec<crate::input::layout::FloatingPaneLayout>>,
    pub current_tiled: usize,
    #[serde(default)]
    pub applied_tiled: Option<TiledLayoutSelection>,
    pub current_floating: usize,
    pub tiled_damaged: bool,
    pub floating_damaged: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiledLayoutSelection {
    pub position: usize,
    pub variant: usize,
    pub pane_count: usize,
}

pub type SwapVariants<Layout> = Vec<(
    Vec<(crate::input::layout::LayoutConstraint, Layout)>,
    Option<String>,
)>;
