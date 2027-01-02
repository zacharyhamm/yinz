//! The `Pane` trait every pane implements, and what the pane containers share with it: the
//! rendered-frame and input types its methods speak, the minimum pane size, the pty resize
//! macro, and the `PaneInfo` projection plugins see.

use crate::output::{CharacterChunk, KittyImageChunk, SixelImageChunk};
use crate::pane_tabs::PaneTabsTransfer;
use crate::panes::grid::{FullDump, PendingNotification, UnrenderedChanges, VisibilityReports};
use crate::panes::kitty_graphics::KittyHostSupport;
use crate::panes::nested_session_modal::GuestModalShortcuts;
use crate::panes::{FloatingPanes, FrameColorOverride, PaneId, TiledPanes};
use crate::pty::VteBytes;
use crate::route::NotificationEnd;
use crate::thread_bus::ThreadSenders;
use crate::ui::{
    loading_indication::LoadingIndication,
    pane_boundaries_frame::{FrameParams, PaneFrame, ScaledTitle},
};
use crate::{ClientId, PluginId, PtyWriteInstruction};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::PathBuf;
use std::time::Instant;
use yinz_ipc::nested_session::NestedSessionMessage;
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::{AgentInfo, AgentSettings, SessionUsage};
use yinz_types::data::{
    InputMode, PaletteColor, PaneContents, PaneInfo, PaneInfoFocus, PaneInfoGeometry, PaneInfoRect,
    RegexHighlight,
};
use yinz_types::geometry::Direction;
use yinz_types::in_band_resize::InBandResize;
use yinz_types::input::command::RunCommand;
use yinz_types::input::layout::{Run, RunPluginLocation};
use yinz_types::internal_ids::SessionName;
use yinz_types::keys::KeyWithModifier;
use yinz_types::mouse::{MouseEvent, MouseEventType};
use yinz_types::pane_size::{Offset, PaneGeom, SizeInPixels, TerminalSize};
use yinz_types::pointer::PointerOffset;
use yinz_types::position::Position;
use yinz_types::structured_render::CellDensity;
use yinz_types::style::{Style, Styling};

#[macro_export]
macro_rules! resize_pty {
    ($pane:expr_2021, $senders:expr_2021, $character_cell_size:expr_2021) => {{
        $crate::resize_pty!($pane, $senders, $character_cell_size, ResizePty)
    }};
    ($pane:expr_2021, $senders:expr_2021, $character_cell_size:expr_2021, $instruction:ident) => {{
        match $pane.pid() {
            PaneId::Terminal(ref pid) => {
                use $crate::PtyWriteInstruction;
                let err_context = || "Failed to send resize pty instruction".to_string();
                let size = $pane.pty_size(*$character_cell_size.borrow());
                $senders
                    .send_to_pty_writer(PtyWriteInstruction::$instruction(
                        *pid,
                        size.cols,
                        size.rows,
                        size.width_in_pixels,
                        size.height_in_pixels,
                    ))
                    .and_then(|()| $pane.report_pty_size(size, &$senders))
                    .with_context(err_context)
            },
            PaneId::Plugin(ref pid) => {
                let err_context = || format!("failed to resize plugin {pid}");
                $senders
                    .send_to_plugin(PluginInstruction::Resize(
                        *pid,
                        $pane.get_content_columns(),
                        $pane.get_content_rows(),
                    ))
                    .with_context(err_context)
            },
        }
    }};
}

// Defined in yinz-types so layouts can check against them too, and re-exported under the path
// the pane layer has always named them by.
pub use yinz_types::pane_size::{MIN_TERMINAL_HEIGHT, MIN_TERMINAL_WIDTH};

pub type HoldForCommand = Option<RunCommand>;

/// One rendered frame of a pane: its character chunks, the raw vte output to forward to the
/// client (if any), and its sixel and kitty image chunks.
pub type RenderedPane = (
    Vec<CharacterChunk>,
    Option<String>,
    Vec<SixelImageChunk>,
    Vec<KittyImageChunk>,
);

/// What rendering a terminal pane consumes on behalf of every viewer. See
/// [`TerminalPaneOps::shared_render_state`].
pub struct SharedRenderState {
    pub(crate) unrendered: UnrenderedChanges,
    /// Where the other viewers were last drawn another user's cursor.
    pub(crate) fake_cursor_locations: HashSet<(usize, usize)>,
}

/// Terminal replies, host queries, and output side effects.
pub trait TerminalPaneIo {
    fn drain_messages_to_pty(&mut self) -> Vec<Vec<u8>>;
    /// Mode 2048. The PTY writer sends its reports, so they are not among the drained messages.
    fn in_band_resize(&self) -> &InBandResize;
    /// Mode 2033 and what the program was last told.
    fn visibility_reports_mut(&mut self) -> &mut VisibilityReports;
    /// Whether a change of visibility can be reported now. Not while the process leaves for
    /// another server, which would lose the report, or after it exited.
    fn reports_visibility(&self) -> bool;
    /// Learned source palettes to retain in the pane's supervisor.
    fn update_detected_agent_theme(
        &mut self,
        state: Option<yinz_types::agent::theme::DetectedAgentTheme>,
    );
    fn drain_agent_theme_updates(&mut self) -> Vec<yinz_types::agent::theme::AgentThemeEvent>;
    /// Whitelisted terminal queries to forward to the host terminal.
    fn drain_forwarded_queries(&mut self) -> Vec<crate::host_query::HostQuery>;
    fn drain_nested_session_messages(&mut self) -> Vec<NestedSessionMessage>;
    /// Buffer PTY input until the host reply reaches the pane's stdin, preserving stream order.
    fn arm_forward_pause(&mut self);
    /// Resume parsing, returning whether the pane was previously paused.
    fn clear_forward_pause(&mut self) -> bool;
    /// Drain buffered input for Tab to re-feed after delivering the host reply.
    fn drain_pending_pty_input(&mut self) -> Vec<u8>;
    fn is_forward_paused(&self) -> bool;
    /// Queue a CSI ?997 theme notification only when the application opted in with CSI ?2031 h.
    fn push_color_palette_dsr(&mut self, mode: yinz_types::style::HostTerminalThemeMode);
    fn drain_clipboard_updates(&mut self) -> Vec<String>;
    fn drain_desktop_notifications(&mut self) -> Vec<PendingNotification>;
    fn drain_osc7_cwd(&mut self) -> Option<std::path::PathBuf>;
    /// See [`Grid::take_screen_replaced`](crate::panes::grid::Grid::take_screen_replaced).
    fn take_screen_replaced(&mut self) -> bool;
    fn take_image_update(&mut self) -> bool;
}

/// Plugin input delivery, per-client output, and loading state.
pub trait PluginPaneControl {
    /// A missing client grid is different from a rendered blank screen.
    fn dump_for_client(&self, client: ClientId, full: bool, ansi: bool) -> Option<String>;
    fn restore_layout_metadata(
        &mut self,
        metadata: &yinz_types::data::PaneMetadataMap,
        pane_tabs: Option<yinz_types::pane_tabs::PaneTabsLayout>,
    ) -> Result<()>;
    fn update_plugin_location(&mut self, location: RunPluginLocation);
    /// The pane is a bar of a saved or moved tab that has nothing but bars. It counts as one until
    /// its plugin has loaded. Whether it can be selected is for the plugin to say, not for this.
    fn restore_as_bar(&mut self);
    fn update_loading_indication(&mut self, loading_indication: LoadingIndication);
    fn start_loading_indication(&mut self, loading_indication: LoadingIndication);
    /// A load of the plugin's instance for `client_id` alone, while the plugin keeps running for
    /// the other clients: only that client's grid shows it.
    fn start_client_loading_indication(
        &mut self,
        client_id: ClientId,
        loading_indication: LoadingIndication,
    );
    /// `client_id`'s instance rendered: its own loading indication, if any, is over.
    fn end_client_loading_indication(&mut self, client_id: ClientId);
    fn progress_animation_offset(&mut self);
    /// Write the pane's own text, such as a loading indication or an error.
    fn handle_plugin_bytes(&mut self, client_id: ClientId, bytes: VteBytes) {
        self.handle_plugin_frame(client_id, bytes, None);
    }
    fn set_bar_layout(&mut self, client: ClientId, layout: Option<yinz_types::tab_bar::BarLayout>);
    fn bar_layout(&self, client: ClientId) -> Option<&yinz_types::tab_bar::BarLayout>;
    /// Draw a frame the plugin rendered for this client.
    fn handle_plugin_frame(
        &mut self,
        client_id: ClientId,
        bytes: VteBytes,
        ribbon_arrows: Option<bool>,
    );
    /// Whether the client sees nothing of this plugin yet: no frame but empty ones was drawn since
    /// the client came or the plugin loaded, and there is no error to show instead.
    fn awaits_first_frame(&self, client_id: ClientId) -> bool;
    fn show_cursor(&mut self, client_id: ClientId, cursor_position: Option<(usize, usize)>);
    fn set_mouse_selection_support(&mut self, selection_support: bool);
    fn adjust_input_to_plugin(
        &mut self,
        key_with_modifier: &Option<KeyWithModifier>,
        raw_input_bytes: Vec<u8>,
        client_id: Option<ClientId>,
    ) -> Option<AdjustedInput>;
    /// Deliver one pointer event to this plugin, optionally targeting a single client.
    fn send_mouse(&self, mouse: yinz_types::data::Mouse, client_id: Option<ClientId>)
        -> Result<()>;
    /// Whether the plugin got input from this client since the last call.
    fn take_input_from(&self, client_id: ClientId) -> bool;
}

/// Layout geometry and mutations applied by the solver.
pub trait PaneGeometry {
    fn pid(&self) -> PaneId;
    /// Layout coordinates retain the requested rectangle; use `render_geom` for presentation.
    fn x(&self) -> usize {
        self.current_geom().x
    }
    fn y(&self) -> usize {
        self.current_geom().y
    }
    fn cols(&self) -> usize {
        self.current_geom().cols.as_usize()
    }
    fn rows(&self) -> usize {
        self.current_geom().rows.as_usize()
    }
    fn position_and_size(&self) -> PaneGeom;
    fn geom_override(&self) -> Option<PaneGeom>;
    /// Layout geometry: its override if it has one, else its own, before presentation caps.
    fn current_geom(&self) -> PaneGeom {
        self.geom_override()
            .unwrap_or_else(|| self.position_and_size())
    }
    /// Keep requested layout geometry intact when presentation is capped.
    fn render_geom(&self) -> PaneGeom {
        self.constrain_render_geom(self.current_geom())
    }
    fn constrain_render_geom(&self, mut geom: PaneGeom) -> PaneGeom {
        if let Some((x, cols)) = self.render_width() {
            geom.x = x;
            geom.cols.set_inner(cols);
        }
        self.constrain_content_width(geom)
    }
    fn constrain_content_width(&self, mut geom: PaneGeom) -> PaneGeom {
        let limit = self.max_content_width();
        if limit > 0 {
            let offset = self.get_content_offset();
            let width = limit
                .saturating_add(offset.left)
                .saturating_add(offset.right);
            let spare = geom.cols.as_usize().saturating_sub(width);
            geom.x += spare / 2;
            geom.cols.decrease_inner(spare);
        }
        geom
    }
    fn max_content_width(&self) -> usize {
        0
    }
    /// Horizontal presentation geometry, leaving requested layout sizes intact.
    fn render_width(&self) -> Option<(usize, usize)> {
        None
    }
    fn get_content_offset(&self) -> Offset {
        Offset::default()
    }
    fn min_width(&self) -> usize {
        MIN_TERMINAL_WIDTH
    }
    fn min_height(&self) -> usize {
        MIN_TERMINAL_HEIGHT
    }
    fn set_geom(&mut self, position_and_size: PaneGeom);
    fn set_geom_override(&mut self, pane_geom: PaneGeom);
    fn reset_size_and_position_override(&mut self);
    fn right_boundary_x_coords(&self) -> usize {
        self.x() + self.cols()
    }
    fn bottom_boundary_y_coords(&self) -> usize {
        self.y() + self.rows()
    }
    fn is_directly_right_of(&self, other: PaneGeom) -> bool {
        self.x() == other.x + other.cols.as_usize()
    }
    fn is_directly_left_of(&self, other: PaneGeom) -> bool {
        self.x() + self.cols() == other.x
    }
    fn is_directly_below(&self, other: PaneGeom) -> bool {
        self.y() == other.y + other.rows.as_usize()
    }
    fn is_directly_above(&self, other: PaneGeom) -> bool {
        self.y() + self.rows() == other.y
    }
    /// Shared layout rows allow horizontal navigation between adjacent panes.
    fn horizontally_overlaps_with(&self, other: PaneGeom) -> bool {
        self.get_horizontal_overlap_with(other) > 0
    }
    /// Number of shared layout rows, or zero for empty, touching or disjoint spans.
    fn get_horizontal_overlap_with(&self, other: PaneGeom) -> usize {
        std::cmp::min(self.y() + self.rows(), other.y + other.rows.as_usize())
            .saturating_sub(std::cmp::max(self.y(), other.y))
    }
    /// Shared layout columns allow vertical navigation between adjacent panes.
    fn vertically_overlaps_with(&self, other: PaneGeom) -> bool {
        self.get_vertical_overlap_with(other) > 0
    }
    /// Number of shared layout columns, or zero for empty, touching or disjoint spans.
    fn get_vertical_overlap_with(&self, other: PaneGeom) -> usize {
        std::cmp::min(self.x() + self.cols(), other.x + other.cols.as_usize())
            .saturating_sub(std::cmp::max(self.x(), other.x))
    }
}

/// Presentation state used to navigate a tiled layout.
pub trait TiledGridPane: PaneGeometry {
    fn selectable(&self) -> bool;
    /// Whether this is a bar around the content of the tab, and not content itself.
    fn is_bar(&self) -> bool {
        !self.selectable()
    }
    fn active_at(&self) -> Instant;
    fn borderless(&self) -> bool;
}

/// Operations backed by a terminal emulator or its process.
pub trait TerminalPaneOps: TerminalPaneIo {
    /// The density to reserve space for when packing an agent pane.
    fn density_for_width(&self) -> Option<CellDensity>;

    // Semantic state and migration
    /// Emulator state only: destination identity and geometry remain local.
    fn terminal_state(&self) -> Result<String, String>;
    fn restore_terminal_state(&mut self, state: &str) -> Result<(), String>;
    fn validate_migration(&self) -> Result<(), String>;
    fn migration_state(&self) -> Result<serde_json::Value, String>;
    fn restore_migration_state(&mut self, state: serde_json::Value) -> Result<(), String>;
    fn set_provisional_text_budget(
        &mut self,
        budget: Option<yinz_terminal::panes::grid::ProvisionalTextBudget>,
    );
    fn provisional_text_deadline(&self) -> Option<Instant>;
    fn expire_provisional_text(&mut self, now: Instant);
    fn provisional_text(
        &self,
        columns: Range<usize>,
        rows: usize,
        remaining: &mut usize,
    ) -> Option<Vec<yinz_terminal::output::CharacterChunk>>;
    fn serialize(&self, scrollback_lines_to_serialize: Option<usize>) -> Option<String>;
    fn serialize_handoff(
        &self,
        scrollback: Option<usize>,
        budget: usize,
    ) -> Option<(String, Option<yinz_types::agent::theme::AgentThemeHandoff>)>;
    fn set_warp_pending(&mut self, pending: bool);
    fn held_for_warp(&self) -> Option<yinz_types::data::HeldTerminal>;
    /// The app of a client that this pane shows. It has no process and no command then.
    fn app(&self) -> Option<&yinz_types::app_pane::AppPane>;
    /// Show an app of a client from now on.
    fn set_app(&mut self, app: yinz_types::app_pane::AppPane);

    // Process lifecycle
    fn set_launch_command(&mut self, command: RunCommand, settings: AgentSettings);
    fn set_running_program(&mut self, program: Option<String>);
    fn set_remote_host(&mut self, host: Option<String>);
    fn hold(&mut self, exit_status: Option<i32>, is_first_run: bool, run_command: RunCommand);
    fn is_held(&self) -> bool;
    /// The pane's root process was stopped, or started running again.
    fn set_suspended(&mut self, suspended: bool);
    /// The pane's root process is stopped and can only be woken from out here.
    fn is_suspended(&self) -> bool;
    fn exited(&self) -> bool;
    fn exit_status(&self) -> Option<i32>;
    fn update_exit_status(&mut self, exit_status: i32);
    fn rerun(&mut self) -> Option<RunCommand> {
        self.respawn(None, false)
    }
    /// Restart a held command pane, either with its own command (`None`) or with a
    /// `replacement`. Returns the command to spawn, or `None` when the pane is not a held
    /// command pane.
    fn respawn(
        &mut self,
        replacement: Option<RunCommand>,
        keep_scrollback: bool,
    ) -> Option<RunCommand>;
    fn restart_error(&self) -> Option<String>;
    fn agent_restart_command(
        &self,
        session: yinz_types::agent::control::AgentRestartSession,
        prompt: Option<&str>,
    ) -> Result<RunCommand, String>;
    fn clear_agent_session_id(&mut self);

    // Agent and program status
    /// The agent running in this pane, as the session knows it.
    fn agent_info(&self) -> Option<&AgentInfo>;
    /// Replace the pane's agent record; answers whether it changed.
    fn set_agent_info(&mut self, agent: Option<AgentInfo>) -> bool;
    /// Remains true after the active agent record is cleared on SessionEnd.
    fn was_an_agent(&self) -> bool;
    fn is_detected_agent(&self) -> bool;
    fn set_detected_agent(&mut self, detected: bool);
    fn launch_settings(&self) -> &AgentSettings;
    fn set_launch_settings(&mut self, settings: AgentSettings);
    fn session_usage(&self) -> Option<&SessionUsage>;
    fn set_session_usage(&mut self, usage: Option<SessionUsage>);
    fn agent_settings(&self) -> &AgentSettings;
    fn update_agent_settings(&mut self, settings: &AgentSettings);
    fn last_hook_at_ms(&self) -> Option<i64>;
    fn set_last_hook_at_ms(&mut self, at: i64);
    fn last_agent_cwd(&self) -> Option<&str>;
    fn last_agent_session_id(&self) -> Option<&str>;
    /// The folder that the conversation of [`last_agent_session_id`](Self::last_agent_session_id)
    /// started in, if it is known. A provider can find the conversation from there, while
    /// [`last_agent_cwd`](Self::last_agent_cwd) follows the agent to other folders.
    fn agent_start_cwd(&self) -> Option<&str>;
    fn set_agent_start_cwd(&mut self, cwd: Option<String>);
    fn last_agent_kind(&self) -> Option<&str>;
    /// Counts user input delivered to this pane, independent of its current tab.
    fn agent_input_revision(&self) -> u64;
    /// Input revision of the latest unmodified Enter delivered to this pane.
    fn agent_enter_revision(&self) -> u64;
    /// When input last reached this pane, as counted by [`TerminalPaneOps::agent_input_revision`].
    fn agent_input_at(&self) -> Option<Instant>;
    /// Record submitted input and return whether program-status applicability changed.
    fn record_agent_input(&mut self, is_enter: bool) -> bool;
    fn program_status(&self) -> yinz_types::program_status::ProgramStatusView;
    /// Runtime change counter for status ingestion; reading it never clones history.
    fn program_status_revision(&self) -> u64;
    fn retire_program_status(&mut self);
    /// A decoration to compose in front of the title, whatever the title is.
    ///
    /// Set by whoever knows something durable about the pane that its own title
    /// cannot be trusted to keep — agent-service puts an agent's checkout here.
    /// Only relevant for terminal panes.
    fn set_title_prefix(&mut self, prefix: Option<String>);
    fn set_agent_hook_flash(&mut self, flash: bool);
    /// Clients whose next Esc confirms input to this pane; only their frame shows the hint.
    fn set_pending_agent_escape_clients(&mut self, clients: HashSet<ClientId>);

    // Nested sessions
    fn is_nested_guest(&self) -> bool;
    fn set_is_nested_guest(&mut self, is_nested_guest: bool);
    fn set_guest_modal(&mut self, client_ids: &[ClientId]);
    fn clear_guest_modal(&mut self, client_id: ClientId);
    fn clear_all_guest_modals(&mut self);
    fn guest_modal_selection(&self, client_id: ClientId) -> Option<usize>;
    fn has_guest_modal_for_any_client(&self) -> bool;
    fn set_guest_choice_indicator(
        &mut self,
        client_id: ClientId,
        indicator: Option<GuestChoiceIndicator>,
    );
    fn guest_choice_indicator(&self, client_id: ClientId) -> Option<GuestChoiceIndicator>;
    fn clear_all_guest_choice_indicators(&mut self);
    fn set_guest_session_name(&mut self, session_name: Option<SessionName>);
    fn guest_session_name(&self) -> Option<SessionName>;
    fn set_guest_modal_shortcuts(&mut self, shortcuts: GuestModalShortcuts);
    fn guest_modal_shortcuts(&self) -> GuestModalShortcuts;

    // Terminal input and emulator reports
    fn handle_pty_bytes(&mut self, bytes: VteBytes);
    fn adjust_input_to_terminal(
        &mut self,
        key_with_modifier: &Option<KeyWithModifier>,
        raw_input_bytes: Vec<u8>,
        raw_input_bytes_are_kitty: bool,
        client_id: Option<ClientId>,
    ) -> Option<AdjustedInput>;
    fn supports_bracketed_paste(&self) -> bool;
    fn terminal_emulator_wants_mouse(&self) -> bool;
    /// Whether the program wants pointer motion inside a cell.
    fn wants_pixel_motion(&self) -> bool;
    fn is_alternate_mode_active(&self) -> bool;
    /// `offset` is where in the cell of `event` the pointer is, if a client said so.
    fn mouse_event(
        &self,
        event: &MouseEvent,
        offset: Option<PointerOffset>,
        client_id: ClientId,
    ) -> Option<String>;
    /// See [`yinz_terminal::panes::grid::Grid::web_mouse_reports`].
    fn web_mouse_reports(&self, reports: Vec<u8>) -> Vec<u8>;
    fn mouse_left_click(&self, position: &Position, is_held: bool) -> Option<String>;
    fn mouse_scroll_up(&self, position: &Position) -> Option<String>;
    fn mouse_scroll_down(&self, position: &Position) -> Option<String>;
    fn focus_event(&self) -> Option<String>;
    fn unfocus_event(&self) -> Option<String>;
    fn update_kitty_keyboard_protocol_disabled(&mut self, disabled: bool);
    fn update_sixel_host_support(&mut self, supported: bool);
    /// The pane is not on screen, and shows none of its images until it renders again.
    fn hide_images(&self);
    fn has_bell(&self) -> bool;
    fn consume_bell(&mut self);
    fn osc7_payload(&self) -> Option<&str>;
    fn set_bell_notification(&mut self, val: bool);
    fn get_bell_notification(&self) -> bool;
    fn set_notification_end(&mut self, notification_end: Option<NotificationEnd>);

    // Scrollback, search, and shell prompts
    fn scroll_position(&self) -> (usize, usize);
    fn clear_screen(&mut self);
    fn clear_scroll(&mut self);
    fn is_scrolled(&self) -> bool;
    fn scroll_up(&mut self, count: usize);
    fn scroll_down(&mut self, count: usize);
    fn update_search_term(&mut self, needle: &str);
    fn search_down(&mut self);
    fn search_up(&mut self);
    fn toggle_search_case_sensitivity(&mut self);
    fn toggle_search_whole_words(&mut self);
    fn toggle_search_wrap(&mut self);
    fn clear_search(&mut self);
    /// The word and the logical line the cursor is over, as text.
    ///
    /// Both queries walk the same grid rows for the context menu.
    fn text_around_position(&self, position: &Position) -> Option<TextAroundPosition>;
    fn scroll_to_previous_prompt(&mut self, client_id: ClientId);
    fn scroll_to_next_prompt(&mut self, client_id: ClientId);
    fn select_command_at_scroll_position(&mut self, client_id: ClientId);
    /// The output of the last completed OSC 133 command, also starting its feedback flash.
    fn copy_last_command_output(&mut self) -> Option<String>;
    fn clear_command_output_flash(&mut self);

    // Presentation and capture
    fn set_plugin_regex_highlights(
        &mut self,
        plugin_id: PluginId,
        highlights: Vec<RegexHighlight>,
        style: &Style,
    );
    fn clear_plugin_highlights(&mut self, plugin_id: PluginId);
    fn set_hover_position(&mut self, position: Option<Position>) -> bool;
    fn cached_hover_tooltip(&self) -> Option<String>;
    /// The URL the cell at `position` links to, detected in its text or set with OSC 8.
    fn link_at(&self, position: &Position) -> Option<String>;
    fn plugin_highlight_at(
        &self,
        position: &Position,
    ) -> Option<(PluginId, String, String, BTreeMap<String, String>)>;
    fn render_fake_cursor(
        &mut self,
        cursor_color: PaletteColor,
        text_color: PaletteColor,
    ) -> Option<CharacterChunk>;
    /// Have the next render hold the whole grid, for clients whose view of it changed. Frames
    /// stay as they are.
    fn render_whole_grid(&mut self);
    /// Where `viewer` sees the cursor of `owner`, another client focused on this pane.
    fn fake_cursor_cells(&self, viewer: ClientId, owner: ClientId) -> FakeCursorCells;
    fn drain_fake_cursors(&mut self) -> Option<HashSet<(usize, usize)>>;
    /// Remember again the drained fake cursors whose rows no render has sent yet. Call it before
    /// a render that only some clients get, which would use those rows up for the others.
    fn keep_unsent_fake_cursors(&mut self);
    /// The state a render shares between viewers, taken before a render that recovers only one
    /// of them. Give it back with `finish_client_recovery`.
    fn shared_render_state(&self) -> SharedRenderState;
    /// Leave what the other viewers have and are owed as it was before the recovery. Returns
    /// true if the pane now needs a render for all of them.
    fn finish_client_recovery(&mut self, state: SharedRenderState) -> bool;
    fn web_terminal_frame(
        &mut self,
        after: Option<&str>,
    ) -> Option<yinz_types::agent::control::TerminalFrame>;
    fn clear_web_terminal_snapshot(&mut self);
    /// Whether `web_terminal_frame(after)` would now return a snapshot or new output.
    /// Reading has no side effects, so the screen can test parked readers every turn.
    fn web_terminal_has_update(&self, after: Option<&str>) -> bool;
    fn dump_screen_with_ansi(&self, full: bool, client_id: Option<ClientId>) -> String;
    /// A full dump with all that the program has printed, as it will read once the pane is at the
    /// bottom. That can be more than the pane has parsed: `queued` is output that is held back
    /// while the pane is scrolled, and the pane itself holds some while it waits for the answer to
    /// a query. The pane stays as it is, and is still to be given `queued`.
    fn full_dump(&self, queued: &[VteBytes], ansi: bool) -> FullDump {
        self.full_dump_from(&mut queued.iter().map(Vec::as_slice), ansi)
    }
    fn full_dump_from<'a>(
        &'a self,
        queued: &mut dyn Iterator<Item = &'a [u8]>,
        ansi: bool,
    ) -> FullDump;
    fn update_agent_theme_mapping(&mut self, mapping: yinz_types::agent::theme::AgentThemeMapping);
    /// The server-owned colors shared applications are told about (OSC 10/11/4).
    fn update_application_baseline(&mut self, baseline: yinz_types::style::ApplicationBaseline);
    fn set_pane_default_colors(&mut self, fg: Option<String>, bg: Option<String>);
    fn get_pane_default_colors(&self) -> (Option<String>, Option<String>);
}

pub trait Pane: TiledGridPane {
    fn metadata(&self) -> &yinz_types::data::PaneMetadataMap;
    fn metadata_mut(&mut self) -> &mut yinz_types::data::PaneMetadataMap;
    fn terminal(&self) -> Option<&dyn TerminalPaneOps> {
        None
    }
    fn terminal_mut(&mut self) -> Option<&mut dyn TerminalPaneOps> {
        None
    }
    fn plugin_control(&self) -> Option<&dyn PluginPaneControl> {
        None
    }
    fn plugin_control_mut(&mut self) -> Option<&mut dyn PluginPaneControl> {
        None
    }
    fn get_content_x(&self) -> usize {
        self.render_geom().x + self.get_content_offset().left
    }
    fn get_content_y(&self) -> usize {
        self.y() + self.get_content_offset().top + self.content_header_rows()
    }
    /// Content columns can differ from the pane's columns: with a frame they are 2 less.
    fn get_content_columns(&self) -> usize {
        let offset = self.get_content_offset();
        self.render_geom()
            .cols
            .as_usize()
            .saturating_sub(offset.left + offset.right)
    }
    /// Content rows can differ from the pane's rows: with a frame they are 2 less, and the
    /// header rows come off too.
    fn get_content_rows(&self) -> usize {
        let offset = self.get_content_offset();
        self.rows()
            .saturating_sub(offset.top + offset.bottom + self.content_header_rows())
    }
    /// The columns and rows an emulator behind a visible rectangle of `visible` has. A
    /// terminal pane with smaller text has more than it shows, and one with larger text has fewer;
    /// every other pane has exactly what it shows.
    fn logical_size_of(&self, visible: (usize, usize)) -> (usize, usize) {
        visible
    }
    /// The size of the emulated grid, which is also what the process is told.
    fn logical_size(&self) -> (usize, usize) {
        self.logical_size_of((self.get_content_columns(), self.get_content_rows()))
    }
    /// The pixel size of this pane's cells, given the one ordinary panes share.
    fn pty_cell(&self, shared: Option<SizeInPixels>) -> Option<SizeInPixels> {
        shared
    }
    /// The window size of the process behind this pane.
    fn pty_size(&self, shared_cell: Option<SizeInPixels>) -> TerminalSize {
        let (cols, rows) = self.logical_size();
        TerminalSize::of_cells(cols, rows, self.pty_cell(shared_cell))
    }
    /// Have the PTY writer report the size in-band, if the program asked for that. It follows
    /// `resize_pty!`, so that the writer reports a size only after the PTY has it.
    fn report_pty_size(&self, size: TerminalSize, senders: &ThreadSenders) -> Result<()> {
        let (PaneId::Terminal(terminal_id), Some(terminal)) = (self.pid(), self.terminal()) else {
            return Ok(());
        };
        let in_band_resize = terminal.in_band_resize();
        if !in_band_resize.is_enabled() {
            return Ok(());
        }
        senders
            .send_to_pty_writer(PtyWriteInstruction::ReportPtySize {
                terminal_id,
                size,
                in_band_resize: in_band_resize.downgrade(),
            })
            .context("request in-band size report")
    }
    /// Size a terminal pane's grid by `density` instead of by its visible rectangle, or return
    /// it to ordinary sizing. Returns whether that changed anything; the caller resizes the PTY.
    fn set_density(&mut self, density: Option<CellDensity>) -> bool {
        self.request_density(density).is_some() && self.apply_density()
    }
    /// Record a changed request and return the PTY size before it. Defer grid sizing until
    /// the pane has its final width so the emulator never reflows in the old rectangle.
    fn request_density(&mut self, _density: Option<CellDensity>) -> Option<TerminalSize> {
        None
    }
    /// Update the grid if the layout didn't already do so. The caller resizes the PTY.
    fn apply_density(&mut self) -> bool {
        false
    }
    /// Rows drawn below the content offset's top and above the content: the subtitle, plus
    /// anything a pane type adds there, such as a plugin pane's tab bar.
    fn content_header_rows(&self) -> usize {
        self.subtitle_rows()
    }
    /// Initialize per-client state when a client joins the tab, preserving existing output.
    fn add_client(&mut self, _client_id: ClientId) {}
    /// Forget state only when a client leaves the session, not when it changes tabs.
    fn remove_client(&mut self, client_id: ClientId);
    /// Replay consumed content for a watcher without invalidating frame caches.
    fn prepare_content_replay(&mut self, client_id: ClientId);
    /// Redraw one client's contents and frame after its host display was lost.
    /// Shared terminal dirty state must be consumed before rendering other clients again.
    fn prepare_full_render_for_client(&mut self, client_id: ClientId);
    /// Preserve shared terminal replay metadata while another client's targeted pass runs.
    fn take_rendered_lines(&mut self) -> Option<yinz_terminal::output::RenderedLines> {
        None
    }
    fn restore_rendered_lines(&mut self, _rendered: yinz_terminal::output::RenderedLines) {}
    /// How far the pane's view is scrolled back into its scrollback, with the epoch the offset
    /// belongs to. Native viewers animate a change between two offsets of one epoch.
    fn viewport_scroll_state(&self) -> Option<(usize, u64)> {
        None
    }
    /// Replay one client's frame without dirtying its contents.
    fn invalidate_frame(&mut self, client_id: ClientId);
    /// The frame this client was last drawn, unless it was invalidated since.
    fn last_frame(&self, client_id: ClientId) -> Option<&PaneFrame>;
    /// Layout intent survives presentation changes such as a collapsed tab bar.
    fn configured_rows(&self) -> yinz_types::pane_size::Dimension {
        self.position_and_size().rows
    }
    fn set_configured_rows(&mut self, _rows: yinz_types::pane_size::Dimension) {}
    /// Apply a complete layout before resizing content. Grid-backed panes override this to avoid
    /// reflowing through intermediate sizes when a frame becomes part of a shared container.
    fn set_layout(
        &mut self,
        geom: PaneGeom,
        geom_override: Option<PaneGeom>,
        borderless: bool,
        content_offset: Offset,
    ) {
        self.set_geom(geom);
        if let Some(geom_override) = geom_override {
            self.set_geom_override(geom_override);
        } else {
            self.reset_size_and_position_override();
        }
        self.set_borderless_with_content_offset(borderless, content_offset);
    }
    fn character_cell_size_possibly_changed(&mut self);
    /// Seed layout contents before the pane's process or plugin produces output.
    fn set_initial_contents(&mut self, contents: &str);
    /// Returns the cursor position relative to `render_geom` and whether it is visible.
    /// For a client it is `None` outside the part of the grid that client's frame shows. Without
    /// a client it is the cell in the shared grid, past the content rect if the grid is larger.
    /// The position is returned unconditionally (as long as the cursor is within
    /// bounds) so that the host terminal can position the cursor for IME even
    /// when the app has hidden it. The bool is true when the cursor is visible.
    fn cursor_coordinates(&self, client_id: Option<ClientId>) -> Option<(usize, usize, bool)>;
    /// Give `client`'s content its own logical columns and rows, independent of the content
    /// rect, or return it to that rect with `None`. Returns whether the size changed. Only
    /// `Tab::sync_pane_grids` calls this: it derives the size in every render pass, and tells
    /// the plugin host about every change. For each client a `None` follows the last `Some`,
    /// before the pane forgets the client, so the host keeps no size for one that left.
    ///
    /// `None` crops a plugin's frame to what viewers of the content rect were already shown,
    /// because no frame may follow. The pane's own text and grids with images are resized.
    fn set_client_grid_size(&mut self, _client: ClientId, _size: Option<(usize, usize)>) -> bool {
        false
    }
    /// The size `set_client_grid_size` gave this client, if any.
    fn client_grid_size(&self, _client: ClientId) -> Option<(usize, usize)> {
        None
    }
    /// Every client whose content has its own size.
    fn clients_with_grid_size(&self) -> Vec<ClientId> {
        vec![]
    }
    /// Whether this client's content shows images, which only the outer grid can place. Images in
    /// a shell's scrollback do not count.
    fn client_grid_has_images(&self, _client: ClientId) -> bool {
        false
    }
    /// The cursor within this client's own logical grid. `cursor_coordinates` instead keeps
    /// to the content rect, and has no position for a cursor beyond it.
    fn client_grid_cursor(&self, _client: ClientId) -> Option<(usize, usize)> {
        None
    }
    /// Chunks that replace part of the content rect's crop of an independent grid.
    fn cropped_content_overlay(&self, _client: ClientId) -> Vec<CharacterChunk> {
        vec![]
    }
    /// Whether what `client` sees here is drawn in the frame alone, in place of the shell: the
    /// guest session modal or the message of a loading pane tab. An own grid would hide it.
    fn client_sees_frame_only(&self, _client: ClientId) -> bool {
        false
    }
    /// Settle which part of a shared grid `client` sees, before a pass draws it.
    fn refresh_client_view(&mut self, _client: ClientId) {}
    /// Move `client`'s view of a shared grid and hold it there. Returns whether it moved.
    fn pan_client_view(&mut self, _client: ClientId, _direction: Direction) -> bool {
        false
    }
    /// Let `client`'s view follow the cursor again, after a pan or a search or prompt jump.
    /// Returns whether it moved.
    fn follow_cursor_for_client(&mut self, _client: ClientId) -> bool {
        false
    }
    /// Start `client`'s view from scratch, for an id that now belongs to another attachment.
    fn forget_client_view(&mut self, _client: ClientId) {}
    /// The part of a shared grid `client` sees, or `None` when its frame shows all of it.
    fn client_view(&self, _client: ClientId) -> Option<ClientView> {
        None
    }
    /// Whether `client`'s last complete paint showed another part of the shared grid.
    fn client_view_is_stale(&self, _client: ClientId) -> bool {
        false
    }
    /// Remember what `client` was just painted with: its view, or without `shell` something that
    /// stands in for the shell.
    fn record_client_paint(&mut self, _client: ClientId, _shell: bool) {}
    /// The grid cell at `position` for `client`: a cell of its own grid if `in_own_grid`, else
    /// of the content rect. Positions outside either map to the cells beyond the view.
    fn grid_position(&self, client: ClientId, position: Position, in_own_grid: bool) -> Position {
        let Some(view) = self.client_view(client) else {
            return position;
        };
        let (x, y) = match view.own.filter(|_| in_own_grid) {
            Some(own) => own.offset,
            None => view.frame,
        };
        let mut position = position;
        position.change_column(position.column() + x);
        position.change_line(position.line() + y as isize);
        position
    }
    /// Whether `position`, from [`Self::grid_position`], is in the blanks that fill a view
    /// larger than the grid.
    fn is_past_grid(&self, client: ClientId, position: &Position) -> bool {
        self.client_view(client).is_some_and(|view| {
            position.column() >= view.logical.0 || position.line() >= view.logical.1 as isize
        })
    }
    fn is_mid_frame(&self) -> bool {
        false
    }
    /// When this pane's synchronized-output lock lapses, if it holds one.
    fn sync_output_deadline(&self) -> Option<Instant> {
        None
    }
    /// Releases a synchronized-output lock that lapsed by `now`. Returns true if the pane now
    /// needs a render.
    fn expire_sync_output(&mut self, _now: Instant) -> bool {
        false
    }
    fn set_render_width(&mut self, width: Option<(usize, usize)>) -> bool {
        self.apply_render_width(width, self.get_content_offset(), self.render_geom())
    }
    /// Returns whether the displayed rectangle changed.
    fn set_max_content_width(&mut self, width: usize) -> bool {
        let before = self.render_geom();
        self.request_max_content_width(width);
        self.apply_render_width(self.render_width(), self.get_content_offset(), before)
    }
    /// Make the limit available to the layout solver without resizing the grid yet.
    fn request_max_content_width(&mut self, width: usize);
    /// Apply the solved width and frame together so a shared pane never reflows
    /// at the new width with its old insets.
    fn apply_render_width(
        &mut self,
        width: Option<(usize, usize)>,
        offset: Offset,
        before: PaneGeom,
    ) -> bool;
    fn should_render(&self) -> bool;
    fn set_should_render(&mut self, should_render: bool);
    fn set_selectable(&mut self, selectable: bool);
    fn render(&mut self, client_id: Option<ClientId>) -> Result<Option<RenderedPane>>;
    /// Return frame character chunks and optional raw terminal output, or `None` when unchanged.
    fn render_frame(
        &mut self,
        client_id: ClientId,
        frame_params: FrameParams,
        input_mode: InputMode,
    ) -> Result<Option<(Vec<CharacterChunk>, Option<String>)>>;
    fn render_terminal_title(
        &self,
        input_mode: InputMode,
        session_name: Option<&SessionName>,
    ) -> String;
    fn update_name(&mut self, name: &str);
    fn dump_screen(&self, _full: bool, _client_id: Option<ClientId>) -> String {
        "".to_owned()
    }
    fn set_active_at(&mut self, instant: Instant);
    fn invalidate_all_frames(&mut self);
    fn set_content_offset(&mut self, offset: Offset);
    fn cursor_shape_csi(&self) -> String {
        "\u{1b}[0 q".to_string() // default to non blinking block
    }
    fn contains(&self, position: &Position) -> bool {
        self.render_geom().contains(position)
    }
    fn start_selection(&mut self, start: &Position, client_id: ClientId);
    fn update_selection(&mut self, position: &Position, client_id: ClientId);
    fn end_selection(&mut self, end: &Position, client_id: ClientId);
    /// End the mouse selection `client_id` was making here without a release: its gesture
    /// was cut off elsewhere. The selection keeps its extent and stops following the pointer
    /// and the output; nothing is copied.
    fn finalize_selection(&mut self, client_id: ClientId);
    fn reset_selection(&mut self, client_id: Option<ClientId>);
    fn start_text_selection(&mut self, client_id: ClientId);
    fn move_text_selection(&mut self, direction: Direction, client_id: ClientId);
    fn swap_text_selection_ends(&mut self, client_id: ClientId);
    fn remember_copied_text_selection(&mut self, client_id: ClientId);
    fn finish_text_selection(&mut self, client_id: ClientId);
    fn supports_mouse_selection(&self) -> bool {
        true
    }
    fn get_selected_text(&self, client_id: ClientId) -> Option<String>;
    /// Host defaults for chrome animation, excluding application and pane overrides.
    fn host_colors(&self) -> (PaletteColor, PaletteColor) {
        let palette = yinz_types::style::Palette::default();
        (palette.fg, palette.bg)
    }
    /// Invalidate all cached rows and frames and schedule a repaint for every client.
    /// A pane can be idle when a layout change exposes it.
    fn render_full_viewport(&mut self);
    fn relative_position(&self, position_on_screen: &Position) -> Position {
        position_on_screen.relative_to(self.get_content_y(), self.get_content_x())
    }
    fn position_is_on_frame(&self, position: &Position) -> bool {
        if !self.contains(position) {
            return false;
        }
        let geom = self.render_geom();
        if (geom.x..self.get_content_x()).contains(&position.column()) {
            // position is on left border
            return true;
        }
        if (self.get_content_x() + self.get_content_columns()..(geom.x + geom.cols.as_usize()))
            .contains(&position.column())
        {
            // position is on right border
            return true;
        }
        if (self.y() as isize..self.get_content_y() as isize).contains(&position.line()) {
            // position is on top border
            return true;
        }
        if ((self.get_content_y() + self.get_content_rows()) as isize
            ..(self.y() + self.rows()) as isize)
            .contains(&position.line())
        {
            // position is on bottom border
            return true;
        }
        false
    }
    fn get_edge_at_position(&self, position: &Position) -> Option<PaneEdge> {
        let pos_line = usize::try_from(position.line()).ok()?;
        if !self.contains(position) {
            return None;
        }

        let pos_col = position.column();
        let geom = self.render_geom();
        let mid_col = geom.x + geom.cols.as_usize() / 2;
        let mid_line = geom.y + geom.rows.as_usize() / 2;

        let is_left = pos_col < mid_col;
        let is_top = pos_line < mid_line;

        Some(match (is_top, is_left) {
            (true, true) => PaneEdge::TopLeft,
            (true, false) => PaneEdge::TopRight,
            (false, true) => PaneEdge::BottomLeft,
            (false, false) => PaneEdge::BottomRight,
        })
    }
    fn intercept_mouse_event_on_frame(&mut self, event: &MouseEvent, client_id: ClientId) -> bool {
        if let MouseEventType::Press = event.event_type
            && self.position_is_on_frame(&event.position)
            && let Some(frame) = self.last_frame(client_id)
            && frame.clicked_on_pinned(self.relative_position(&event.position))
        {
            self.toggle_pinned();
            return true;
        }
        false
    }
    /// The titles of the frame last rendered for `client_id`, in the cells its window draws
    /// titles in.
    fn scaled_titles(&self, client_id: ClientId) -> &[ScaledTitle] {
        self.last_frame(client_id)
            .filter(|_| !self.borderless())
            .map_or(&[], PaneFrame::scaled_titles)
    }
    fn store_pane_name(&mut self);
    fn load_pane_name(&mut self);
    fn set_borderless(&mut self, borderless: bool) {
        let offset = if borderless {
            Offset::default()
        } else {
            Offset::frame(1)
        };
        self.set_borderless_with_content_offset(borderless, offset);
    }
    /// Set border metadata and the content inset together, without a temporary frame resize.
    fn set_borderless_with_content_offset(&mut self, borderless: bool, offset: Offset);
    fn set_exclude_from_sync(&mut self, exclude_from_sync: bool);
    fn exclude_from_sync(&self) -> bool;
    fn frame_colors(&self) -> &Styling;
    fn frame_override(&self) -> Option<&FrameColorOverride>;
    fn frame_override_mut(&mut self) -> &mut Option<FrameColorOverride>;
    fn set_frame_override(&mut self, value: FrameColorOverride) {
        if FrameColorOverride::set_if_changed(self.frame_override_mut(), value) {
            self.set_should_render(true);
        }
    }
    fn add_red_pane_frame_color_override(
        &mut self,
        error_text: Option<String>,
        owner: Option<ClientId>,
    ) {
        let color = self.frame_colors().exit_code_error.base;
        self.set_frame_override(FrameColorOverride::new(color, error_text, owner));
    }
    fn add_highlight_pane_frame_color_override(
        &mut self,
        text: Option<String>,
        owner: Option<ClientId>,
    ) {
        let highlight = &self.frame_colors().frame_highlight;
        let color = match self.pid() {
            PaneId::Plugin(_) => highlight.base,
            PaneId::Terminal(_) => highlight.emphasis_0,
        };
        self.set_frame_override(FrameColorOverride::new(color, text, owner));
    }
    /// A bell flash applies to all clients and fades out on its own.
    fn flash_pane_frame_color_override(&mut self, now: Instant) {
        let color = self.frame_colors().frame_highlight.emphasis_0;
        *self.frame_override_mut() = Some(FrameColorOverride::flashing(color, now));
    }
    fn frame_color_override_strength_is_settled(&self, now: Instant) -> bool {
        self.frame_override()
            .is_none_or(|value| value.is_faded_out(now))
    }
    /// A client can clear only its own override. Passing None clears any override.
    fn clear_pane_frame_color_override(&mut self, client_id: Option<ClientId>) {
        if self
            .frame_override()
            .is_some_and(|value| value.is_cleared_by(client_id))
        {
            *self.frame_override_mut() = None;
            self.set_should_render(true);
        }
    }
    fn frame_override_for(&self, client_id: ClientId) -> Option<&FrameColorOverride> {
        self.frame_override()
            .filter(|value| value.applies_to(client_id))
    }
    /// The renderer blends the visible color at the current point in the bell fade.
    fn frame_color_override(&self, client_id: ClientId) -> Option<(PaletteColor, f32)> {
        self.frame_override_for(client_id)
            .map(|value| (value.color, value.strength(Instant::now())))
    }
    /// Start of the current human-input waiting episode, retained until that wait ends.
    fn waiting_pulse_started_at(&self) -> Option<Instant> {
        None
    }
    /// Whether the waiting border is still in its bounded pulse window at `now`. Past the window
    /// the border holds a static highlight and needs no animation ticks. Derived from elapsed
    /// time since [`Pane::waiting_pulse_started_at`], never from tick count.
    fn waiting_pulse_is_animating(&self, _now: Instant) -> bool {
        false
    }
    /// Sample the pulse strength once per frame.
    fn sample_waiting_pulse(&mut self, _now: Instant, _enabled: bool) {}
    fn waiting_pulse(&self) -> Option<f32> {
        None
    }
    fn tooltip_owner(&self) -> Option<ClientId> {
        None
    }
    fn set_tooltip_owner(&mut self, _owner: ClientId) {}
    fn invoked_with(&self) -> &Option<Run>;
    fn is_setup_wizard(&self) -> bool {
        matches!(self.invoked_with(), Some(Run::Plugin(plugin)) if plugin.is_setup_wizard())
    }
    fn is_builtin_tab_bar(&self) -> bool {
        matches!(self.invoked_with(), Some(Run::Plugin(plugin))
            if plugin.presentation().tab_bar)
    }
    fn set_title(&mut self, title: String);
    fn current_title(&self) -> String;
    fn set_subtitle(&mut self, subtitle: Option<String>);
    fn take_pane_tabs_transfer(&mut self) -> Option<PaneTabsTransfer>;
    fn set_pane_tabs_transfer(&mut self, transfer: PaneTabsTransfer);
    fn pending_pane_tabs_layout(&self) -> Option<&yinz_types::pane_tabs::PaneTabsLayout> {
        None
    }
    fn take_pane_tabs_layout(&mut self) -> Option<yinz_types::pane_tabs::PaneTabsLayout> {
        None
    }
    fn agent_title(&self) -> crate::ui::agent_title::AgentTitle {
        crate::ui::agent_title::AgentTitle {
            state: None,
            hook_flash: false,
        }
    }
    fn set_pane_tab_titles(&mut self, titles: Vec<crate::ui::agent_title::AgentTitle>);
    fn pane_tab_titles(&self) -> &[crate::ui::agent_title::AgentTitle];
    fn set_pane_tabs_views(
        &mut self,
        views: std::collections::HashMap<ClientId, crate::pane_tabs::PaneTabsView>,
    );
    fn pane_tabs_view(&self, client: ClientId) -> crate::pane_tabs::PaneTabsView;
    fn set_pane_tabs(&mut self, tabs: Option<yinz_types::pane_tabs::PaneTabsInfo>);
    fn pane_tabs(&self) -> Option<&yinz_types::pane_tabs::PaneTabsInfo>;
    fn subtitle(&self) -> Option<&str>;
    fn set_subtitle_enabled(&mut self, enabled: bool);
    fn subtitle_enabled(&self) -> bool;
    /// Extra content inset, computed from the current geometry so shrinking a pane
    /// never spends its last content row on a subtitle. The base frame offset is
    /// kept separate because stack members copy it between panes.
    fn subtitle_rows(&self) -> usize {
        let offset = self.get_content_offset();
        usize::from(
            self.subtitle_enabled()
                && self.subtitle().is_some()
                && !self.borderless()
                && offset.top > 0
                && self.rows().saturating_sub(offset.top + offset.bottom) > 1
                && self.cols() > offset.left + offset.right
                && !self.current_geom().is_collapsed_in_stack(),
        )
    }
    /// `current_title()`, prefixed with where the pane is: the remote hostname
    /// for a pane running on another host, and whatever `set_title_prefix` last
    /// said. Use this for anything a human looks at; `current_title()` stays the
    /// raw title for session serialization / layouts / plugins.
    fn display_title(&self) -> String {
        self.current_title()
    }
    fn stack_list_entry_label(&self, _same_worktree: bool) -> String {
        self.display_title()
    }
    fn custom_title(&self) -> Option<String>;
    fn can_lend_title(&self) -> bool {
        self.has_explicit_title()
    }
    fn has_explicit_title(&self) -> bool {
        false
    }
    fn rename(&mut self, buf: Vec<u8>);
    fn update_theme(&mut self, theme: Styling);
    /// The theme's default and ANSI colors for this pane, or `None` to show each viewer's own.
    fn update_terminal_theme(&mut self, theme: Option<yinz_types::style::TerminalTheme>);
    fn set_selection_options(&mut self, osc133_command_selection: bool, word_separators: &str);
    fn update_arrow_fonts(&mut self, should_support_arrow_fonts: bool);
    fn update_render_options(&mut self, styled_underlines: bool, osc8_hyperlinks: bool);
    fn update_kitty_host_support(&mut self, supported: KittyHostSupport);
    fn update_rounded_corners(&mut self, rounded_corners: bool);
    fn toggle_pinned(&mut self) {
        self.set_pinned(!self.position_and_size().is_pinned);
    }
    fn set_pinned(&mut self, should_be_pinned: bool);
    fn reset_logical_position(&mut self);
    fn pane_contents(
        &self,
        client_id: Option<ClientId>,
        get_full_scrollback: bool,
        max_scrollback_lines: Option<usize>,
    ) -> PaneContents;
    fn pane_contents_with_ansi(
        &self,
        client_id: Option<ClientId>,
        get_full_scrollback: bool,
        max_scrollback_lines: Option<usize>,
    ) -> PaneContents;
}

/// The part of a shared terminal grid one client sees. Two equal views show the same cells.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientView {
    /// The client's own grid. The frame beneath it is `frame`.
    pub own: Option<OwnGridView>,
    /// The first grid cell in the content rect.
    pub frame: (usize, usize),
    pub frame_size: (usize, usize),
    /// The size of the shared grid.
    pub logical: (usize, usize),
    /// A loading pane tab's message stands in for the shell.
    pub placeholder: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnGridView {
    pub offset: (usize, usize),
    pub size: (usize, usize),
}

/// Another client's cursor in what one viewer sees, relative to the content's first cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FakeCursorCells {
    pub frame: Option<(usize, usize)>,
    pub own: Option<(usize, usize)>,
}

/// What a terminal pane can say about the cell under a pointer. Both fields are independently
/// absent: a click past the end of a line has no word but still has a line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TextAroundPosition {
    pub word: Option<String>,
    pub line: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestChoiceIndicator {
    Descended,
    Dismissed,
}

#[derive(Clone, Debug)]
pub enum AdjustedInput {
    WriteBytesToTerminal(Vec<u8>),
    /// The terminal's keyboard protocol cannot represent this key.
    UnencodableKey(KeyWithModifier),
    /// The pane is held and was asked to run its command again. The tab hands this to the
    /// screen (`ScreenInstruction::RerunCommandPane`) rather than to the pty: the screen's
    /// re-run is the one that fires `agent_start` for an exited agent coming back.
    ReRunCommandInThisPane,
    /// Send `SIGCONT` to a pane whose root process was stopped by `^Z`. Nothing
    /// inside the pane can do this: the process is stopped, and a command pane
    /// has no shell above it to run `fg`.
    ResumeSuspendedProcessInThisPane,
    CloseThisPane,
    DropToShellInThisPane {
        working_dir: Option<PathBuf>,
    },
    WriteKeyToPlugin(KeyWithModifier),
    GuestModalSelectionChanged,
    GuestModalZoom,
    GuestModalDescend,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaneEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub fn get_next_terminal_position(
    tiled_panes: &TiledPanes,
    floating_panes: &FloatingPanes,
) -> usize {
    let tiled_panes_count = tiled_panes
        .get_panes()
        .filter(|(k, _)| match k {
            PaneId::Plugin(_) => false,
            PaneId::Terminal(_) => true,
        })
        .count();
    let floating_panes_count = floating_panes
        .get_panes()
        .filter(|(k, _)| match k {
            PaneId::Plugin(_) => false,
            PaneId::Terminal(_) => true,
        })
        .count();
    tiled_panes_count + floating_panes_count + 1
}

pub fn pane_info_for_pane(
    pane_id: &PaneId,
    pane: &dyn Pane,
    current_pane_group: &HashMap<ClientId, Vec<PaneId>>,
) -> PaneInfo {
    let index_in_pane_group: BTreeMap<ClientId, usize> = current_pane_group
        .iter()
        .filter_map(|(client_id, pane_ids)| {
            pane_ids
                .iter()
                .position(|p_id| p_id == &pane.pid())
                .map(|position| (*client_id, position))
        })
        .collect();
    let mut pane_info = PaneInfo {
        metadata: pane.metadata().clone(),
        pane_tabs: pane.pane_tabs().cloned(),
        title: pane.current_title(),
        display_title: Some(pane.display_title()),
        index_in_pane_group,
        geometry: PaneInfoGeometry {
            outer: PaneInfoRect {
                x: yinz_types::position::Column::new(pane.render_geom().x),
                y: yinz_types::position::Row::new(pane.y()),
                rows: yinz_types::position::RowCount::new(pane.rows()),
                columns: yinz_types::position::ColumnCount::new(pane.render_geom().cols.as_usize()),
            },
            content: PaneInfoRect {
                x: yinz_types::position::Column::new(pane.get_content_x()),
                y: yinz_types::position::Row::new(pane.get_content_y()),
                rows: yinz_types::position::RowCount::new(pane.get_content_rows()),
                columns: yinz_types::position::ColumnCount::new(pane.get_content_columns()),
            },
            cursor: pane
                .cursor_coordinates(None)
                .and_then(|(x, y, is_visible)| if is_visible { Some((x, y)) } else { None })
                .map(Into::into),
        },
        focus: PaneInfoFocus {
            is_selectable: pane.selectable(),
            ..Default::default()
        },
        ..Default::default()
    };

    if let Some(terminal) = pane.terminal() {
        (pane_info.default_fg, pane_info.default_bg) = terminal.get_pane_default_colors();
        pane_info.process.exited = terminal.exited();
        pane_info.process.exit_status = terminal.exit_status();
        pane_info.process.is_held = terminal.is_held();
        pane_info.process.restart_error = terminal.restart_error();
        pane_info.process.last_agent_session_id =
            terminal.last_agent_session_id().map(str::to_owned);
        pane_info.process.last_hook_at_ms = terminal.last_hook_at_ms();
        pane_info.process.agent = terminal.agent_info().cloned();
        if pane_info.process.agent.is_some() {
            pane_info.process.session_usage = terminal.session_usage().cloned();
            pane_info.process.agent_settings = terminal.agent_settings().clone();
        }
        pane_info.process.program_status = terminal.program_status();
    }
    match pane_id {
        PaneId::Terminal(terminal_id) => {
            pane_info.id = PaneId::Terminal(*terminal_id);
            if let Some(Run::Command(command)) = pane.invoked_with() {
                pane_info.process.target = command.target.clone();
            }
            pane_info.process.terminal_command =
                pane.invoked_with().as_ref().and_then(|c| match c {
                    Run::Command(run_command) => Some(run_command.to_string()),
                    _ => None,
                });
        },
        PaneId::Plugin(plugin_id) => {
            pane_info.id = PaneId::Plugin(*plugin_id);
            pane_info.process.plugin_url = pane.invoked_with().as_ref().and_then(|c| match c {
                Run::Plugin(run_plugin_or_alias) => Some(run_plugin_or_alias.pane_url()),
                _ => None,
            });
        },
    }
    pane_info
}
