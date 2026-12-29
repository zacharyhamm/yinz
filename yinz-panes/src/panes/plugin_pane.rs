use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use yinz_runtime::shared::make_terminal_title;
use yinz_types::internal_ids::{PluginId, SessionName};
use yinz_types::mouse::{MouseEvent, MouseEventType};

use crate::output::{CharacterChunk, KittyImageChunk, SixelImageChunk};
use crate::pane::{AdjustedInput, Pane, PaneGeometry, PluginPaneControl, TiledGridPane};
use crate::panes::{
    grid::Grid,
    kitty_graphics::{KittyApcInterceptor, KittyHostSupport, KittyImageStore, Piece},
    sixel::SixelImageStore,
    terminal_pane::{BRACKETED_PASTE_BEGIN, BRACKETED_PASTE_END},
    FrameColorOverride, LinkHandler, PaneEnvironment, PaneId, EMPTY_TERMINAL_CHARACTER,
};
use crate::plugins::PluginInstruction;
use crate::pty::VteBytes;
use crate::ui::{
    loading_indication::LoadingIndication,
    pane_boundaries_frame::{FrameParams, PaneFrame, ScaledTitle},
};
use crate::ClientId;
use std::cell::RefCell;
use std::rc::Rc;
use vte;
use yinz_runtime::{channels::SenderWithContext, errors::prelude::*};
use yinz_types::data::PaneContents;
use yinz_types::geometry::Direction;
use yinz_types::keys::{BareKey, KeyWithModifier};
use yinz_types::pane_size::PaneGeom;
use yinz_types::pane_size::{Offset, SizeInPixels};
use yinz_types::position::Position;
use yinz_types::style::{Palette, Style, Styling};
use {
    yinz_types::data::Event,
    yinz_types::data::InputMode,
    yinz_types::data::Mouse,
    yinz_types::data::PaletteColor,
    yinz_types::input::layout::{Run, RunPluginLocation, RunPluginOrAlias},
};
macro_rules! get_or_create_grid {
    ($self:ident, $client_id:ident) => {{
        let (cols, rows) = $self.client_logical_size($client_id);
        let osc8_hyperlinks = true; // N/A for plugins, always enabled
        let explicitly_disable_kitty_keyboard_protocol = false; // N/A for plugins

        $self.grids.entry($client_id).or_insert_with(|| {
            let mut grid = Grid::new(
                rows,
                cols,
                $self.terminal_emulator_colors.clone(),
                $self.terminal_emulator_color_codes.clone(),
                $self.link_handler.clone(),
                $self.character_cell_size.clone(),
                $self.sixel_image_store.clone(),
                $self.kitty_image_store.clone(),
                Style {
                    terminal: None,
                    ..$self.style
                },
                $self.debug,
                $self.arrow_fonts,
                $self.styled_underlines,
                osc8_hyperlinks,
                explicitly_disable_kitty_keyboard_protocol,
            );
            grid.hide_cursor();
            grid.update_kitty_host_support($self.kitty_host_support);
            grid
        })
    }};
}

pub struct PluginPane {
    metadata: yinz_types::data::PaneMetadataMap,
    pid: PluginId,
    pane_tabs_transfer: Option<crate::pane_tabs::PaneTabsTransfer>,
    pane_tabs_views: HashMap<ClientId, crate::pane_tabs::PaneTabsView>,
    pane_tab_titles: Vec<crate::ui::agent_title::AgentTitle>,
    pane_tabs: Option<yinz_types::pane_tabs::PaneTabsInfo>,
    pending_pane_tabs: Option<yinz_types::pane_tabs::PaneTabsLayout>,
    should_render: HashMap<ClientId, bool>,
    selectable: bool,
    geom: PaneGeom,
    configured_rows: yinz_types::pane_size::Dimension,
    geom_override: Option<PaneGeom>,
    content_offset: Offset,
    max_content_width: usize,
    render_width: Option<(usize, usize)>,
    subtitle: Option<String>,
    subtitle_enabled: bool,
    send_plugin_instructions: SenderWithContext<PluginInstruction>,
    active_at: Instant,
    pane_title: String,
    pane_name: String,
    style: Style,
    sixel_image_store: Rc<RefCell<SixelImageStore>>,
    kitty_image_store: Rc<RefCell<KittyImageStore>>,
    terminal_emulator_colors: Rc<RefCell<Palette>>,
    terminal_emulator_color_codes: Rc<RefCell<HashMap<usize, String>>>,
    link_handler: Rc<RefCell<LinkHandler>>,
    character_cell_size: Rc<RefCell<Option<SizeInPixels>>>,
    vte_parsers: HashMap<ClientId, vte::Parser>,
    /// One per client, like the vte parser beside it: a plugin frame can in principle end
    /// mid-sequence, and each client's frames are a stream of their own.
    kitty_interceptors: HashMap<ClientId, KittyApcInterceptor>,
    /// What the host terminals can display, as last pushed down from `Screen`. Held on the pane
    /// as well as on each grid so a client that attaches later gets a correctly-configured grid.
    kitty_host_support: KittyHostSupport,
    grids: HashMap<ClientId, Grid>,
    /// Clients whose grid has its own columns and rows; see `Pane::set_client_grid_size`.
    grid_sizes: HashMap<ClientId, (usize, usize)>,
    /// Clients whose grid holds the pane's own loading or error text instead of a plugin frame.
    /// Nothing draws that text again when the grid's size changes.
    own_text: HashSet<ClientId>,
    /// Clients for which a frame that was not empty was drawn; see `awaits_first_frame`.
    seen_by: HashSet<ClientId>,
    bar_layouts: HashMap<ClientId, yinz_types::tab_bar::BarLayout>,
    cursor_visibility: HashMap<ClientId, Option<(usize, usize)>>,
    prev_pane_name: String,
    frame: HashMap<ClientId, PaneFrame>,
    borderless: bool,
    exclude_from_sync: bool,
    pane_frame_color_override: Option<FrameColorOverride>,
    /// The loading indicator as last written into the pane, so a clock tick that would draw the
    /// same thing writes nothing. See `progress_animation_offset`.
    last_loading_indication: Option<String>,
    tooltip_owner: Option<ClientId>,
    invoked_with: Option<Run>,
    /// See `PluginPaneControl::restore_as_bar`.
    restored_as_bar: bool,
    loading_indication: LoadingIndication,
    /// Instances loading for one client while the plugin keeps running for the others - a client
    /// attaching to a session. Shown in that client's grid alone: the other clients' rendered
    /// content is theirs to keep, and their instances will not re-render it when the newcomer's
    /// load finishes (a state update that changes nothing for them draws nothing).
    client_loads: HashMap<ClientId, ClientLoad>,
    debug: bool,
    arrow_fonts: bool,
    styled_underlines: bool,
    should_be_suppressed: bool,
    text_being_pasted: HashMap<Option<ClientId>, Vec<u8>>,
    supports_mouse_selection: bool,
}

impl PluginPane {
    fn send_event(&self, event: Event, client_id: Option<ClientId>) -> Result<()> {
        self.send_plugin_instructions
            .send(PluginInstruction::Update(vec![(
                Some(self.pid),
                client_id,
                event,
            )]))
            .with_context(|| {
                format!(
                    "failed to deliver input to plugin {} for client {client_id:?}",
                    self.pid
                )
            })
    }
    fn tab_bar_rows(&self) -> usize {
        usize::from(
            self.pane_tabs.is_some()
                && self.rows()
                    > self.content_offset.top + self.content_offset.bottom + self.subtitle_rows(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pid: PluginId,
        position_and_size: PaneGeom,
        send_plugin_instructions: SenderWithContext<PluginInstruction>,
        title: String,
        pane_name: String,
        currently_connected_clients: Vec<ClientId>,
        style: Style,
        invoked_with: Option<Run>,
        environment: &PaneEnvironment,
    ) -> Self {
        let loading_indication = LoadingIndication::new(title.clone()).with_colors(style.colors);
        let mut plugin = PluginPane {
            pid,
            metadata: Default::default(),
            pane_tabs: None,
            pane_tabs_views: HashMap::new(),
            pane_tab_titles: Vec::new(),
            pane_tabs_transfer: None,
            pending_pane_tabs: None,
            should_render: HashMap::new(),
            selectable: true,
            geom: position_and_size,
            configured_rows: position_and_size.rows,
            geom_override: None,
            send_plugin_instructions,
            active_at: Instant::now(),
            frame: HashMap::new(),
            content_offset: Offset::default(),
            max_content_width: 0,
            render_width: None,
            subtitle: None,
            subtitle_enabled: true,
            pane_title: title,
            borderless: false,
            pane_name: pane_name.clone(),
            prev_pane_name: pane_name,
            terminal_emulator_colors: environment.terminal_emulator_colors.clone(),
            terminal_emulator_color_codes: environment.terminal_emulator_color_codes.clone(),
            exclude_from_sync: false,
            link_handler: environment.link_handler.clone(),
            character_cell_size: environment.character_cell_size.clone(),
            sixel_image_store: environment.sixel_image_store.clone(),
            kitty_image_store: environment.kitty_image_store.clone(),
            vte_parsers: HashMap::new(),
            kitty_interceptors: HashMap::new(),
            kitty_host_support: KittyHostSupport::Supported,
            grids: HashMap::new(),
            grid_sizes: HashMap::new(),
            own_text: HashSet::new(),
            seen_by: HashSet::new(),
            bar_layouts: HashMap::new(),
            cursor_visibility: HashMap::new(),
            style,
            pane_frame_color_override: None,
            last_loading_indication: None,
            tooltip_owner: None,
            invoked_with,
            restored_as_bar: false,
            loading_indication,
            client_loads: HashMap::new(),
            debug: environment.debug,
            arrow_fonts: environment.arrow_fonts,
            styled_underlines: environment.styled_underlines,
            should_be_suppressed: false,
            text_being_pasted: HashMap::new(),
            supports_mouse_selection: false,
        };
        for client_id in currently_connected_clients {
            plugin.add_client(client_id);
        }
        plugin
    }
}

/// One client's own load of its instance of the plugin; see `PluginPane::client_loads`.
struct ClientLoad {
    indication: LoadingIndication,
    /// What `last_loading_indication` is for the plugin-wide indicator.
    last_rendered: Option<String>,
}

impl ClientLoad {
    /// The indicator's frame now, remembered as the one last drawn.
    fn render(&mut self) -> String {
        let frame = self.indication.to_string();
        self.last_rendered = Some(frame.clone());
        frame
    }
    /// `render`, unless it would draw the same frame as last time.
    fn render_if_changed(&mut self) -> Option<String> {
        let previous = self.last_rendered.take();
        let frame = self.render();
        (previous.as_deref() != Some(frame.as_str())).then_some(frame)
    }
}

impl PluginPaneControl for PluginPane {
    fn dump_for_client(&self, client: ClientId, full: bool, ansi: bool) -> Option<String> {
        let grid = self.grids.get(&client)?;
        Some(if ansi {
            grid.dump_screen_with_ansi(full)
        } else {
            grid.dump_screen(full)
        })
    }
    fn restore_layout_metadata(
        &mut self,
        metadata: &yinz_types::data::PaneMetadataMap,
        pane_tabs: Option<yinz_types::pane_tabs::PaneTabsLayout>,
    ) -> Result<()> {
        self.metadata.clone_from(metadata);
        self.pending_pane_tabs = pane_tabs;
        if let Some(tabs) = &mut self.pending_pane_tabs {
            let active = tabs
                .tabs
                .get_mut(tabs.active)
                .context("invalid selected pane tab")?;
            self.metadata.append(&mut active.metadata);
            yinz_types::data::pane_metadata_bytes(&self.metadata).map_err(|e| anyhow!(e))?;
        }
        Ok(())
    }

    fn handle_plugin_bytes(&mut self, client_id: ClientId, bytes: VteBytes) {
        self.handle_plugin_frame(client_id, bytes, None);
        self.own_text.insert(client_id);
        self.seen_by.remove(&client_id);
    }
    fn awaits_first_frame(&self, client_id: ClientId) -> bool {
        !self.seen_by.contains(&client_id) && !self.loading_indication.is_error()
    }
    fn set_bar_layout(&mut self, client: ClientId, layout: Option<yinz_types::tab_bar::BarLayout>) {
        if let Some(layout) = layout
            && layout.size == self.client_logical_size(client)
        {
            self.bar_layouts.insert(client, layout);
        } else {
            self.bar_layouts.remove(&client);
        }
    }
    fn bar_layout(&self, client: ClientId) -> Option<&yinz_types::tab_bar::BarLayout> {
        self.bar_layouts
            .get(&client)
            .filter(|layout| layout.size == self.client_logical_size(client))
    }
    fn handle_plugin_frame(
        &mut self,
        client_id: ClientId,
        bytes: VteBytes,
        ribbon_arrows: Option<bool>,
    ) {
        self.set_client_should_render(client_id, true);
        self.bar_layouts.remove(&client_id);
        self.own_text.remove(&client_id);
        if !bytes.is_empty() {
            self.seen_by.insert(client_id);
        }

        let vte_bytes = bytes;

        let grid = get_or_create_grid!(self, client_id);

        // this is part of the plugin contract, whenever we update the plugin and call its render function, we delete the existing viewport
        // and scroll, reset the cursor position and make sure all the viewport is rendered
        grid.delete_viewport_and_scroll();
        grid.reset_cursor_position();
        grid.render_full_viewport();

        let vte_parser = self.vte_parsers.entry(client_id).or_default();
        let interceptor = self
            .kitty_interceptors
            .entry(client_id)
            .or_insert_with(KittyApcInterceptor::new);

        // Kitty graphics arrive as APC, which vte parses into its ignore-string state and drops,
        // so - exactly as `TerminalPane::handle_pty_bytes` does - the bytes are run past an
        // interceptor first and the captured commands handed to the grid directly. None of the
        // pause/forward machinery from that method applies here: a plugin pane has no pty, so
        // there is nothing to forward a query to and nothing to replay afterwards.
        let mut forwarded: Cow<'_, [u8]> = Cow::Borrowed(&[]);
        if let Some(arrows) = ribbon_arrows {
            grid.update_arrow_fonts(arrows);
        }
        for piece in interceptor.split(&vte_bytes) {
            match piece {
                Piece::Run(run) if forwarded.is_empty() => forwarded = Cow::Borrowed(run),
                Piece::Run(run) => forwarded.to_mut().extend_from_slice(run),
                Piece::Forward(fwd) => forwarded.to_mut().extend_from_slice(fwd.as_slice()),
                Piece::CaptureStarted => {
                    // Everything before the command has to reach the grid first: a placement is
                    // positioned by where the cursor is when it arrives.
                    if !forwarded.is_empty() {
                        vte_parser.advance(grid, &forwarded);
                        forwarded = Cow::Borrowed(&[]);
                    }
                },
                Piece::Captured(command) => {
                    if let Some(Err(error)) = grid.handle_kitty_apc(&command) {
                        log::warn!(
                            "plugin kitty command failed: plugin={} client={} image={:?} placement={:?} code={:?} message={} cell={:?} host={:?} images={} bytes={}",
                            self.pid, client_id, error.image_id, error.placement_id,
                            error.code, error.message, *self.character_cell_size.borrow(),
                            self.kitty_host_support, self.kitty_image_store.borrow().image_count(),
                            self.kitty_image_store.borrow().total_bytes(),
                        );
                    }
                    // A plugin has no pty to answer on, so a reply or a forwarded query has
                    // nowhere to go and would otherwise accumulate for the life of the pane.
                    // Plugins should pass `q=2`; this is the belt for the ones that do not.
                    drop(grid.take_pending_messages_to_pty());
                    drop(grid.take_pending_forwarded_queries());
                },
            }
        }
        if !forwarded.is_empty() {
            vte_parser.advance(grid, &forwarded);
        }

        if ribbon_arrows.is_some() {
            grid.update_arrow_fonts(self.arrow_fonts);
        }

        // Plugin frames have no clipboard-write consumer. Unlike terminal output, these
        // grids persist across renders without draining writes, so discard their payloads.
        drop(grid.take_pending_clipboard_updates());

        self.should_render.insert(client_id, true);
    }
    fn show_cursor(&mut self, client_id: ClientId, cursor_position: Option<(usize, usize)>) {
        self.cursor_visibility.insert(client_id, cursor_position);
        self.should_render.insert(client_id, true);
    }
    fn set_should_be_suppressed(&mut self, should_be_suppressed: bool) {
        self.should_be_suppressed = should_be_suppressed;
    }
    fn query_should_be_suppressed(&self) -> bool {
        self.should_be_suppressed
    }
    fn set_mouse_selection_support(&mut self, selection_support: bool) {
        self.supports_mouse_selection = selection_support;
        if !selection_support {
            let client_ids_with_grids: Vec<ClientId> = self.grids.keys().copied().collect();
            for client_id in client_ids_with_grids {
                self.reset_selection(Some(client_id));
            }
        }
    }
    fn adjust_input_to_plugin(
        &mut self,
        key_with_modifier: &Option<KeyWithModifier>,
        mut raw_input_bytes: Vec<u8>,
        client_id: Option<ClientId>,
    ) -> Option<AdjustedInput> {
        if client_id
            .and_then(|c| self.grids.get(&c))
            .is_some_and(|g| g.has_selection())
        {
            // The next input clears a mouse selection's highlight, and only a bare Esc stops
            // there: it is how you let go of a selection, and passing it on as well would close
            // whatever the plugin has open. Anything else still reaches the plugin - swallowing
            // it lost the key after every copy, and for a paste it lost the bracketed-paste
            // opener, so the text arrived as keystrokes the plugin acted on one by one.
            self.reset_selection(client_id);
            let bare_esc = match key_with_modifier {
                Some(key) => key.bare_key == BareKey::Esc && key.has_no_modifiers(),
                None => raw_input_bytes == [27],
            };
            if bare_esc {
                return None;
            }
        }
        if let Some(key_with_modifier) = key_with_modifier {
            Some(AdjustedInput::WriteKeyToPlugin(key_with_modifier.clone()))
        } else if raw_input_bytes.as_slice() == BRACKETED_PASTE_BEGIN {
            self.text_being_pasted.insert(client_id, vec![]);
            None
        } else if raw_input_bytes.as_slice() == BRACKETED_PASTE_END {
            if let Some(text_being_pasted) = self.text_being_pasted.remove(&client_id) {
                match String::from_utf8(text_being_pasted) {
                    Ok(pasted_text) => {
                        self.send_event(Event::PastedText(pasted_text), client_id)
                            .non_fatal();
                    },
                    Err(e) => {
                        log::error!("Failed to convert pasted bytes as utf8 {:?}", e);
                    },
                }
            }
            None
        } else if let Some(pasted_text) = self.text_being_pasted.get_mut(&client_id) {
            pasted_text.append(&mut raw_input_bytes);
            None
        } else {
            Some(AdjustedInput::WriteBytesToTerminal(raw_input_bytes))
        }
    }
    fn send_mouse(&self, mouse: Mouse, client_id: Option<ClientId>) -> Result<()> {
        self.send_event(Event::Mouse(mouse), client_id)
    }
    fn update_plugin_location(&mut self, location: RunPluginLocation) {
        let plugin = match &mut self.invoked_with {
            Some(Run::Plugin(RunPluginOrAlias::RunPlugin(plugin))) => Some(plugin),
            Some(Run::Plugin(RunPluginOrAlias::Alias(alias))) => alias.run_plugin.as_mut(),
            _ => None,
        };
        if let Some(plugin) = plugin {
            plugin.location = location;
        }
    }
    fn restore_as_bar(&mut self) {
        self.restored_as_bar = true;
    }
    fn update_loading_indication(&mut self, loading_indication: LoadingIndication) {
        if loading_indication.ended || loading_indication.is_error() {
            self.restored_as_bar = false;
        }
        if self.loading_indication.ended && !loading_indication.is_error() {
            return;
        }
        if loading_indication.is_error() {
            // An error is shown to every client, and a client's own loading dots must not
            // animate over it.
            self.clear_client_loading_indications();
        }
        self.loading_indication.merge(loading_indication);
        // After an error the client loads are gone, so this reaches every client then.
        self.handle_plugin_bytes_for_clients_without_own_load(
            self.loading_indication.to_string().as_bytes().to_vec(),
        );
    }
    fn start_loading_indication(&mut self, loading_indication: LoadingIndication) {
        // A load for every client (the first, or a reload) supersedes any one client's.
        self.clear_client_loading_indications();
        for grid in self.grids.values_mut() {
            grid.reset_terminal_state();
        }
        self.vte_parsers.clear();
        self.kitty_interceptors.clear();
        self.loading_indication.merge(loading_indication);
        self.handle_plugin_bytes_for_all_clients(
            self.loading_indication.to_string().as_bytes().to_vec(),
        );
    }
    fn start_client_loading_indication(
        &mut self,
        client_id: ClientId,
        loading_indication: LoadingIndication,
    ) {
        if self.loading_indication.is_error() {
            // The plugin-wide error stays up; it says more than "Loading" would.
            return;
        }
        let mut indication =
            LoadingIndication::new(self.pane_title.clone()).with_colors(self.style.colors);
        indication.merge(loading_indication);
        let mut load = ClientLoad {
            indication,
            last_rendered: None,
        };
        // A client the screen has not attached yet has no grid; `add_client` draws the
        // indication when it gets one.
        let frame = self.grids.get_mut(&client_id).map(|grid| {
            grid.reset_terminal_state();
            load.render()
        });
        self.client_loads.insert(client_id, load);
        if let Some(frame) = frame {
            self.vte_parsers.remove(&client_id);
            self.kitty_interceptors.remove(&client_id);
            self.handle_plugin_bytes(client_id, frame.into_bytes());
        }
    }
    fn end_client_loading_indication(&mut self, client_id: ClientId) {
        self.client_loads.remove(&client_id);
    }
    fn progress_animation_offset(&mut self) {
        if !self.loading_indication.ended {
            // The shared clock ticks far faster than the indicator changes, so this is a no-op on
            // most frames - without the comparison a 16ms clock would repaint the whole plugin
            // grid sixty times a second to draw the same four characters.
            //
            // Compared on the rendered string rather than on the dot count, because the dot count
            // is not the only thing that moves: the indicator draws nothing at all for its first
            // 400ms (see `LoadingIndication::fmt`), and gating on the count alone would skip the
            // frame where it first becomes visible and then sit on that decision until the next
            // dot.
            let rendered = self.loading_indication.to_string();
            if self.last_loading_indication.as_deref() != Some(rendered.as_str()) {
                let bytes = rendered.as_bytes().to_vec();
                self.last_loading_indication = Some(rendered);
                self.handle_plugin_bytes_for_clients_without_own_load(bytes);
            }
        }
        // Each client's own load animates in its grid alone, compared the same way.
        let client_frames: Vec<(ClientId, String)> = self
            .client_loads
            .iter_mut()
            .filter(|(client_id, _)| self.grids.contains_key(client_id))
            .filter_map(|(client_id, load)| load.render_if_changed().map(|f| (*client_id, f)))
            .collect();
        for (client_id, frame) in client_frames {
            self.handle_plugin_bytes(client_id, frame.into_bytes());
        }
    }
}

impl PaneGeometry for PluginPane {
    fn pid(&self) -> PaneId {
        PaneId::Plugin(self.pid)
    }
    fn position_and_size(&self) -> PaneGeom {
        self.geom
    }
    fn geom_override(&self) -> Option<PaneGeom> {
        self.geom_override
    }
    fn max_content_width(&self) -> usize {
        self.max_content_width
    }
    fn render_width(&self) -> Option<(usize, usize)> {
        self.render_width
    }
    fn get_content_offset(&self) -> Offset {
        self.content_offset
    }
    fn set_geom(&mut self, position_and_size: PaneGeom) {
        let is_pinned = self.geom.is_pinned;
        self.geom = position_and_size;
        self.geom.is_pinned = is_pinned;
        self.resize_grids();
        self.set_should_render(true);
    }
    fn set_geom_override(&mut self, pane_geom: PaneGeom) {
        self.geom_override = Some(pane_geom);
        self.resize_grids();
        self.set_should_render(true);
    }
    fn reset_size_and_position_override(&mut self) {
        self.geom_override = None;
        self.resize_grids();
        self.set_should_render(true);
    }
    fn reduce_width(&mut self, percent: f64) {
        if let Some(p) = self.geom.cols.as_percent() {
            self.geom.cols.set_percent(p - percent);
            self.resize_grids();
            self.set_should_render(true);
        }
    }
    fn increase_width(&mut self, percent: f64) {
        if let Some(p) = self.geom.cols.as_percent() {
            self.geom.cols.set_percent(p + percent);
            self.resize_grids();
            self.set_should_render(true);
        }
    }
    fn push_down(&mut self, count: usize) {
        self.geom.y += count;
        self.resize_grids();
        self.set_should_render(true);
    }
    fn push_right(&mut self, count: usize) {
        self.geom.x += count;
        self.resize_grids();
        self.set_should_render(true);
    }
    fn pull_left(&mut self, count: usize) {
        self.geom.x -= count;
        self.resize_grids();
        self.set_should_render(true);
    }
    fn pull_up(&mut self, count: usize) {
        self.geom.y -= count;
        self.resize_grids();
        self.set_should_render(true);
    }
}

impl TiledGridPane for PluginPane {
    fn selectable(&self) -> bool {
        self.selectable
    }
    fn is_bar(&self) -> bool {
        !self.selectable || self.restored_as_bar
    }
    fn active_at(&self) -> Instant {
        self.active_at
    }
    fn borderless(&self) -> bool {
        self.borderless
    }
}

impl Pane for PluginPane {
    fn metadata(&self) -> &yinz_types::data::PaneMetadataMap {
        &self.metadata
    }
    fn metadata_mut(&mut self) -> &mut yinz_types::data::PaneMetadataMap {
        &mut self.metadata
    }
    fn plugin_control(&self) -> Option<&dyn PluginPaneControl> {
        Some(self)
    }
    fn plugin_control_mut(&mut self) -> Option<&mut dyn PluginPaneControl> {
        Some(self)
    }
    fn host_colors(&self) -> (PaletteColor, PaletteColor) {
        let palette = self.terminal_emulator_colors.borrow();
        (palette.fg, palette.bg)
    }
    fn content_header_rows(&self) -> usize {
        self.subtitle_rows() + self.tab_bar_rows()
    }
    fn set_layout(
        &mut self,
        mut geom: PaneGeom,
        geom_override: Option<PaneGeom>,
        borderless: bool,
        content_offset: Offset,
    ) {
        geom.is_pinned = self.geom.is_pinned;
        self.geom = geom;
        self.geom_override = geom_override;
        self.borderless = borderless;
        self.content_offset = content_offset;
        self.resize_grids();
        self.set_should_render(true);
    }
    fn character_cell_size_possibly_changed(&mut self) {
        for grid in self.grids.values_mut() {
            grid.character_cell_size_possibly_changed();
        }
        self.render_full_viewport();
    }
    fn set_initial_contents(&mut self, contents: &str) {
        self.handle_plugin_bytes_for_all_clients(format!("{contents}\n\r").into_bytes());
    }
    fn cursor_coordinates(&self, client_id: Option<ClientId>) -> Option<(usize, usize, bool)> {
        let Offset { top, left, .. } = self.content_offset;
        let top = top + self.content_header_rows();
        let client_id = client_id?;
        let (x, y) = self.content_cursor(client_id)?;
        // Larger text can leave the client's grid smaller than the frame.
        let (columns, rows) = self.client_logical_size(client_id);
        let inside =
            x < columns.min(self.get_content_columns()) && y < rows.min(self.get_content_rows());
        // plugins always show cursor when position is set
        inside.then_some((x + left, y + top, true))
    }
    fn set_client_grid_size(&mut self, client: ClientId, size: Option<(usize, usize)>) -> bool {
        if self.grid_sizes.get(&client).copied() == size {
            return false;
        }
        self.bar_layouts.remove(&client);
        match size {
            Some(size) => self.grid_sizes.insert(client, size),
            None => self.grid_sizes.remove(&client),
        };
        let (columns, rows) = self.client_logical_size(client);
        if let Some(grid) = self.grids.get_mut(&client) {
            if size.is_none() && !self.own_text.contains(&client) && !grid.has_images() {
                grid.crop_to_size(rows, columns);
            } else {
                grid.change_size(rows, columns);
            }
            grid.render_full_viewport();
            self.should_render.insert(client, true);
        }
        true
    }
    fn client_grid_size(&self, client: ClientId) -> Option<(usize, usize)> {
        self.grid_sizes.get(&client).copied()
    }
    fn clients_with_grid_size(&self) -> Vec<ClientId> {
        self.grid_sizes.keys().copied().collect()
    }
    fn client_grid_has_images(&self, client: ClientId) -> bool {
        // Not only the visible ones: losing its own grid makes the content smaller, which could
        // move an image out of sight and give the grid back in the next pass.
        self.grids.get(&client).is_some_and(Grid::has_images)
    }
    fn client_grid_cursor(&self, client: ClientId) -> Option<(usize, usize)> {
        let (columns, rows) = self.client_grid_size(client)?;
        self.content_cursor(client)
            .filter(|(x, y)| *x < columns && *y < rows)
    }
    fn cropped_content_overlay(&self, client: ClientId) -> Vec<CharacterChunk> {
        // The grid's own copy of the hint is on its last row, outside the crop of a taller grid.
        self.client_grid_size(client)
            .filter(|(_, rows)| *rows > self.get_content_rows())
            .and_then(|_| self.retry_hint(self.get_content_columns(), self.get_content_rows()))
            .into_iter()
            .collect()
    }
    fn add_client(&mut self, client_id: ClientId) {
        if !self.grids.contains_key(&client_id) {
            let bytes = if let Some(load) = self.client_loads.get_mut(&client_id) {
                load.render().into_bytes()
            } else if !self.loading_indication.ended || self.loading_indication.is_error() {
                self.loading_indication.to_string().into_bytes()
            } else {
                vec![]
            };
            // The normal byte handler also draws any pending permission prompt.
            self.handle_plugin_bytes(client_id, bytes);
        }
    }
    fn remove_client(&mut self, client_id: ClientId) {
        self.text_being_pasted.remove(&Some(client_id));
        self.end_client_loading_indication(client_id);
        self.grids.remove(&client_id);
        self.grid_sizes.remove(&client_id);
        self.bar_layouts.remove(&client_id);
        self.own_text.remove(&client_id);
        self.seen_by.remove(&client_id);
        self.vte_parsers.remove(&client_id);
        self.kitty_interceptors.remove(&client_id);
        self.should_render.remove(&client_id);
        self.cursor_visibility.remove(&client_id);
        self.frame.remove(&client_id);
        self.pane_tabs_views.remove(&client_id);
        self.clear_pane_frame_color_override(Some(client_id));
    }
    fn prepare_content_replay(&mut self, client_id: ClientId) {
        if let Some(grid) = self.grids.get_mut(&client_id) {
            grid.replay_last_render();
            self.should_render.insert(client_id, true);
        }
    }
    fn invalidate_frame(&mut self, client_id: ClientId) {
        self.frame.remove(&client_id);
    }
    fn last_frame(&self, client_id: ClientId) -> Option<&PaneFrame> {
        self.frame.get(&client_id)
    }
    fn prepare_full_render_for_client(&mut self, client_id: ClientId) {
        self.invalidate_frame(client_id);
        if let Some(grid) = self.grids.get_mut(&client_id) {
            grid.render_full_viewport();
            self.should_render.insert(client_id, true);
        }
    }
    fn should_render(&self) -> bool {
        // set should_render for all clients
        self.should_render.values().any(|v| *v)
    }
    fn set_should_render(&mut self, should_render: bool) {
        self.should_render
            .values_mut()
            .for_each(|v| *v = should_render);
    }
    fn render_full_viewport(&mut self) {
        // this marks the pane for a full re-render, rather than just rendering the
        // diff as it usually does with the OutputBuffer
        self.set_should_render(true);
        self.frame.clear();
        for grid in self.grids.values_mut() {
            grid.render_full_viewport();
        }
    }
    fn set_selectable(&mut self, selectable: bool) {
        self.selectable = selectable;
        self.restored_as_bar = false;
    }
    fn render(
        &mut self,
        client_id: Option<ClientId>,
    ) -> Result<
        Option<(
            Vec<CharacterChunk>,
            Option<String>,
            Vec<SixelImageChunk>,
            Vec<KittyImageChunk>,
        )>,
    > {
        let Some(client_id) = client_id else {
            return Ok(None);
        };
        if !self.should_render.get(&client_id).copied().unwrap_or(false) {
            return Ok(None);
        }
        let content_x = self.get_content_x();
        let content_y = self.get_content_y();
        let (columns, rows) = self.client_logical_size(client_id);
        let mut rendered = (vec![], None, vec![], vec![]);
        let selected_here = self
            .pane_tabs
            .as_ref()
            .is_none_or(|tabs| tabs.tabs[tabs.active].plugin_id == Some(self.pid));
        if selected_here && rows > 0 && columns > 0 {
            if let Some(grid) = self.grids.get_mut(&client_id) {
                rendered = grid
                    .render(content_x, content_y, &self.style)?
                    .unwrap_or(rendered);
            }
        } else {
            for row in 0..rows {
                rendered.0.push(CharacterChunk::new(
                    vec![EMPTY_TERMINAL_CHARACTER; columns],
                    content_x,
                    content_y + row,
                ));
            }
        }
        if self.tab_bar_rows() > 0
            && let Some(tabs) = &self.pane_tabs
        {
            let view = self.pane_tabs_view(client_id);
            let characters = crate::pane_tabs::render_bar(
                tabs,
                view,
                tabs.bar_focused.contains(&client_id),
                self.get_content_columns(),
                &self.style,
                &self.pane_tab_titles,
            );
            rendered
                .0
                .push(CharacterChunk::new(characters, content_x, content_y - 1));
            rendered.0.extend(self.retry_hint(columns, rows));
            if !selected_here && rows > 0 {
                let text = match &tabs.tabs[tabs.active].state {
                    yinz_types::pane_tabs::PaneTabLoadState::Loading => "Loading…".to_owned(),
                    yinz_types::pane_tabs::PaneTabLoadState::Failed(error) => {
                        format!("{error} (r: retry)")
                    },
                    _ => "Closed (r: reopen)".to_owned(),
                };
                rendered.0.push(CharacterChunk::new(
                    yinz_types::text::clean_string_from_control_and_linebreak(&text)
                        .chars()
                        .take(columns)
                        .map(crate::panes::TerminalCharacter::new)
                        .collect(),
                    content_x,
                    content_y,
                ));
            }
        }
        self.should_render.insert(client_id, false);
        Ok(Some(rendered))
    }
    fn render_frame(
        &mut self,
        client_id: ClientId,
        mut frame_params: FrameParams,
        input_mode: InputMode,
    ) -> Result<Option<(Vec<CharacterChunk>, Option<String>)>> {
        if self.borderless {
            return Ok(None);
        }
        // Plugin output replaces its viewport; its grid's discarded rows are not scrollback.
        frame_params.show_scroll_indication = false;
        let subtitle = (self.subtitle_rows() > 0)
            .then(|| self.subtitle.clone())
            .flatten()
            .map(|text| (text, self.get_content_y() - self.tab_bar_rows() - 1));
        let frame_geom = frame_params
            .frame_geom_override
            .unwrap_or_else(|| self.render_geom());
        let err_context = || format!("failed to render frame for client {client_id}");
        let frame_color_override = self
            .pane_frame_color_override
            .as_ref()
            .filter(|override_| override_.applies_to(client_id));
        let pane_title = if frame_params.blank_title {
            String::new()
        } else if let Some(text_color_override) =
            frame_color_override.and_then(|override_| override_.text.as_ref())
        {
            text_color_override.into()
        } else if self.pane_name.is_empty()
            && input_mode == InputMode::RenamePane
            && frame_params.is_main_client
        {
            String::from("Enter name...")
        } else if self.pane_name.is_empty() {
            self.grids
                .get(&client_id)
                .and_then(|grid| grid.title().map(str::to_owned))
                .unwrap_or_else(|| self.pane_title.clone())
        } else {
            self.pane_name.clone()
        };

        let is_pinned = frame_geom.is_pinned;
        // A plugin scrolls its own content: the host grid's scrollback says nothing the
        // user can act on, and reporting it froze a `SCROLL: 0/N` into the title.
        let no_scroll_indication = (0, 0);
        let mut frame = PaneFrame::new(
            frame_geom.into(),
            no_scroll_indication,
            pane_title,
            frame_params,
        )
        .is_pinned(is_pinned);
        frame.subtitle = subtitle;

        if !is_pinned && self.frame.get(&client_id) == Some(&frame) {
            return Ok(None);
        }
        let frame_output = frame.render().with_context(err_context)?;
        self.frame.insert(client_id, frame);
        Ok(Some(frame_output))
    }
    fn render_terminal_title(
        &self,
        input_mode: InputMode,
        session_name: Option<&SessionName>,
    ) -> String {
        let pane_title = if self.pane_name.is_empty() && input_mode == InputMode::RenamePane {
            "Enter name..."
        } else if self.pane_name.is_empty() {
            &self.pane_title
        } else {
            &self.pane_name
        };
        make_terminal_title(pane_title, session_name)
    }
    fn update_name(&mut self, name: &str) {
        match name {
            "\0" => {
                self.pane_name = String::new();
            },
            "\u{007F}" | "\u{0008}" => {
                //delete and backspace keys
                self.pane_name.pop();
            },
            c => {
                self.pane_name.push_str(c);
            },
        }
        self.set_should_render(true);
    }
    fn dump_screen(&self, full: bool, client_id: Option<ClientId>) -> String {
        client_id
            .and_then(|client| self.dump_for_client(client, full, false))
            .unwrap_or_default()
    }
    fn set_selection_options(&mut self, osc133_command_selection: bool, word_separators: &str) {
        for grid in self.grids.values_mut() {
            grid.set_selection_options(osc133_command_selection, word_separators);
        }
    }
    fn start_selection(&mut self, start: &Position, client_id: ClientId) {
        if self.supports_mouse_selection
            && let Some(grid) = self.grids.get_mut(&client_id)
        {
            grid.start_selection(start);
            self.set_should_render(true);
        }
    }
    fn update_selection(&mut self, position: &Position, client_id: ClientId) {
        if self.supports_mouse_selection
            && let Some(grid) = self.grids.get_mut(&client_id)
        {
            grid.update_selection(position);
            self.set_should_render(true);
        }
    }
    fn end_selection(&mut self, end: &Position, client_id: ClientId) {
        if self.supports_mouse_selection
            && let Some(grid) = self.grids.get_mut(&client_id)
        {
            grid.end_selection(end);
            // The grid only marks lines dirty; nothing else flips the pane's own
            // flag, and a selection finished by a double-click has no later
            // `update_selection` to do it.
            self.set_should_render(true);
        }
    }
    fn finalize_selection(&mut self, client_id: ClientId) {
        // Only this client's grid: every other client's selection here is its own.
        if self.supports_mouse_selection
            && let Some(grid) = self.grids.get_mut(&client_id)
        {
            grid.finalize_mouse_selection();
        }
    }
    fn reset_selection(&mut self, client_id: Option<ClientId>) {
        if let Some(grid) = client_id.and_then(|c| self.grids.get_mut(&c)) {
            grid.reset_selection();
            self.set_should_render(true);
        }
    }
    fn start_text_selection(&mut self, client_id: ClientId) {
        let position = self
            .cursor_visibility
            .get(&client_id)
            .copied()
            .flatten()
            .map(|(column, line)| Position::new(line as i32, column as u16))
            .unwrap_or_else(|| {
                let (_, rows) = self.client_logical_size(client_id);
                Position::new(rows.saturating_sub(1) as i32, 0)
            });
        if self.supports_mouse_selection
            && let Some(grid) = self.grids.get_mut(&client_id)
        {
            grid.start_text_selection(position);
            self.set_should_render(true);
        }
    }
    fn move_text_selection(&mut self, direction: Direction, client_id: ClientId) {
        if self.supports_mouse_selection
            && let Some(grid) = self.grids.get_mut(&client_id)
        {
            grid.move_text_selection(direction);
            self.set_should_render(true);
        }
    }
    fn swap_text_selection_ends(&mut self, client_id: ClientId) {
        if self.supports_mouse_selection
            && let Some(grid) = self.grids.get_mut(&client_id)
        {
            grid.swap_text_selection_ends();
            self.set_should_render(true);
        }
    }
    fn remember_copied_text_selection(&mut self, client_id: ClientId) {
        if let Some(grid) = self.grids.get_mut(&client_id) {
            grid.remember_copied_text_selection();
        }
    }
    fn finish_text_selection(&mut self, client_id: ClientId) {
        if let Some(grid) = self.grids.get_mut(&client_id) {
            grid.finish_text_selection();
            self.set_should_render(true);
        }
    }
    fn supports_mouse_selection(&self) -> bool {
        self.supports_mouse_selection
    }
    fn get_selected_text(&self, client_id: ClientId) -> Option<String> {
        if let Some(grid) = self.grids.get(&client_id) {
            grid.get_selected_text()
        } else {
            None
        }
    }
    fn set_active_at(&mut self, time: Instant) {
        self.active_at = time;
    }
    fn invalidate_all_frames(&mut self) {
        self.frame.clear();
    }
    fn request_max_content_width(&mut self, width: usize) {
        self.max_content_width = width;
    }
    fn apply_render_width(
        &mut self,
        width: Option<(usize, usize)>,
        offset: Offset,
        before: PaneGeom,
    ) -> bool {
        self.render_width = width;
        if self.content_offset == offset && before == self.render_geom() {
            return false;
        }
        self.content_offset = offset;
        self.resize_grids();
        self.render_full_viewport();
        true
    }
    fn set_content_offset(&mut self, offset: Offset) {
        self.content_offset = offset;
        self.resize_grids();
    }
    fn set_subtitle(&mut self, subtitle: Option<String>) {
        let subtitle = subtitle
            .map(|text| yinz_types::text::clean_string_from_control_and_linebreak(&text))
            .filter(|text| !text.is_empty());
        if self.subtitle != subtitle {
            let rows = self.subtitle_rows();
            self.subtitle = subtitle;
            if rows != self.subtitle_rows() {
                self.resize_grids();
            }
            self.set_should_render(true);
        }
    }
    fn take_pane_tabs_transfer(&mut self) -> Option<crate::pane_tabs::PaneTabsTransfer> {
        self.pane_tabs_transfer.take()
    }
    fn set_pane_tabs_transfer(&mut self, transfer: crate::pane_tabs::PaneTabsTransfer) {
        self.pane_tabs_transfer = Some(transfer);
    }
    fn pending_pane_tabs_layout(&self) -> Option<&yinz_types::pane_tabs::PaneTabsLayout> {
        self.pending_pane_tabs.as_ref()
    }
    fn take_pane_tabs_layout(&mut self) -> Option<yinz_types::pane_tabs::PaneTabsLayout> {
        self.pending_pane_tabs.take()
    }
    fn set_pane_tab_titles(&mut self, titles: Vec<crate::ui::agent_title::AgentTitle>) {
        if self.pane_tab_titles != titles {
            self.pane_tab_titles = titles;
            self.set_should_render(true);
        }
    }
    fn pane_tab_titles(&self) -> &[crate::ui::agent_title::AgentTitle] {
        &self.pane_tab_titles
    }
    fn set_pane_tabs_views(&mut self, views: HashMap<ClientId, crate::pane_tabs::PaneTabsView>) {
        if self.pane_tabs_views != views {
            self.pane_tabs_views = views;
            self.set_should_render(true);
        }
    }
    fn pane_tabs_view(&self, client: ClientId) -> crate::pane_tabs::PaneTabsView {
        self.pane_tabs_views
            .get(&client)
            .copied()
            .unwrap_or_default()
    }
    fn set_pane_tabs(&mut self, tabs: Option<yinz_types::pane_tabs::PaneTabsInfo>) {
        if self.pane_tabs != tabs {
            let had_bar = self.pane_tabs.is_some();
            self.pane_tabs = tabs;
            if had_bar != self.pane_tabs.is_some() {
                self.resize_grids();
            }
            self.set_should_render(true);
        }
    }
    fn pane_tabs(&self) -> Option<&yinz_types::pane_tabs::PaneTabsInfo> {
        self.pane_tabs.as_ref()
    }
    fn subtitle(&self) -> Option<&str> {
        self.subtitle.as_deref()
    }
    fn set_subtitle_enabled(&mut self, enabled: bool) {
        self.subtitle_enabled = enabled;
    }
    fn subtitle_enabled(&self) -> bool {
        self.subtitle_enabled
    }
    fn store_pane_name(&mut self) {
        if self.pane_name != self.prev_pane_name {
            self.prev_pane_name = self.pane_name.clone()
        }
    }
    fn load_pane_name(&mut self) {
        if self.pane_name != self.prev_pane_name {
            self.pane_name = self.prev_pane_name.clone();
            self.set_should_render(true);
        }
    }
    fn set_borderless(&mut self, should_be_borderless: bool) {
        self.set_borderless_with_content_offset(
            should_be_borderless,
            if should_be_borderless {
                Offset::default()
            } else {
                Offset::frame(1)
            },
        );
    }
    fn set_borderless_with_content_offset(&mut self, borderless: bool, offset: Offset) {
        self.borderless = borderless;
        self.set_content_offset(offset);
    }
    fn set_exclude_from_sync(&mut self, exclude_from_sync: bool) {
        self.exclude_from_sync = exclude_from_sync;
    }
    fn exclude_from_sync(&self) -> bool {
        self.exclude_from_sync
    }
    fn add_red_pane_frame_color_override(
        &mut self,
        error_text: Option<String>,
        owner: Option<ClientId>,
    ) {
        let override_ =
            FrameColorOverride::new(self.style.colors.exit_code_error.base, error_text, owner);
        if FrameColorOverride::set_if_changed(&mut self.pane_frame_color_override, override_) {
            self.set_should_render(true);
        }
    }
    fn add_highlight_pane_frame_color_override(
        &mut self,
        text: Option<String>,
        client_id: Option<ClientId>,
    ) {
        let override_ =
            FrameColorOverride::new(self.style.colors.frame_highlight.base, text, client_id);
        if FrameColorOverride::set_if_changed(&mut self.pane_frame_color_override, override_) {
            self.set_should_render(true);
        }
    }
    fn frame_color_override_strength_is_settled(&self, now: Instant) -> bool {
        self.pane_frame_color_override
            .as_ref()
            .is_none_or(|override_| override_.is_faded_out(now))
    }
    fn flash_pane_frame_color_override(&mut self, now: Instant) {
        self.pane_frame_color_override = Some(FrameColorOverride::flashing(
            self.style.colors.frame_highlight.emphasis_0,
            now,
        ));
    }
    fn clear_pane_frame_color_override(&mut self, client_id: Option<ClientId>) {
        if self
            .pane_frame_color_override
            .as_ref()
            .is_some_and(|override_| override_.is_cleared_by(client_id))
        {
            self.pane_frame_color_override = None;
            self.set_should_render(true);
        }
    }
    fn frame_color_override(&self, client_id: ClientId) -> Option<PaletteColor> {
        self.pane_frame_color_override
            .as_ref()
            .filter(|override_| override_.applies_to(client_id))
            .map(|override_| override_.color)
    }
    fn frame_color_override_strength(&self, client_id: ClientId) -> f32 {
        self.pane_frame_color_override
            .as_ref()
            .filter(|override_| override_.applies_to(client_id))
            .map_or(1.0, |override_| override_.strength(Instant::now()))
    }
    fn tooltip_owner(&self) -> Option<ClientId> {
        self.tooltip_owner
    }
    fn set_tooltip_owner(&mut self, owner: ClientId) {
        self.tooltip_owner = Some(owner);
    }
    fn invoked_with(&self) -> &Option<Run> {
        &self.invoked_with
    }
    fn configured_rows(&self) -> yinz_types::pane_size::Dimension {
        self.configured_rows
    }
    fn set_configured_rows(&mut self, rows: yinz_types::pane_size::Dimension) {
        self.configured_rows = rows;
    }
    fn set_title(&mut self, title: String) {
        if self.pane_title != title {
            self.pane_title = title;
            self.set_should_render(true);
        }
    }
    fn current_title(&self) -> String {
        if self.pane_name.is_empty() {
            self.pane_title.to_owned()
        } else {
            self.pane_name.to_owned()
        }
    }
    fn custom_title(&self) -> Option<String> {
        if self.pane_name.is_empty() {
            None
        } else {
            Some(self.pane_name.clone())
        }
    }
    fn rename(&mut self, buf: Vec<u8>) {
        self.pane_name = String::from_utf8_lossy(&buf).to_string();
        self.set_should_render(true);
    }
    fn update_theme(&mut self, theme: Styling) {
        self.style.colors = theme;
        for grid in self.grids.values_mut() {
            grid.update_theme(theme);
        }
    }
    fn update_kitty_host_support(&mut self, supported: KittyHostSupport) {
        self.kitty_host_support = supported;
        for grid in self.grids.values_mut() {
            grid.update_kitty_host_support(supported);
        }
    }
    fn update_arrow_fonts(&mut self, should_support_arrow_fonts: bool) {
        self.arrow_fonts = should_support_arrow_fonts;
        for grid in self.grids.values_mut() {
            grid.update_arrow_fonts(should_support_arrow_fonts);
        }
        self.set_should_render(true);
    }
    fn update_render_options(&mut self, styled_underlines: bool, _osc8_hyperlinks: bool) {
        // links are always on for a plugin, see `get_or_create_grid`
        self.styled_underlines = styled_underlines;
        for grid in self.grids.values_mut() {
            grid.update_render_options(styled_underlines, true);
        }
        self.set_should_render(true);
    }
    fn update_rounded_corners(&mut self, rounded_corners: bool) {
        if self.style.rounded_corners != rounded_corners {
            self.style.rounded_corners = rounded_corners;
            self.frame.clear();
            self.set_should_render(true);
        }
    }
    fn toggle_pinned(&mut self) {
        self.set_pinned(!self.geom.is_pinned);
    }
    fn set_pinned(&mut self, should_be_pinned: bool) {
        if self.geom.is_pinned != should_be_pinned {
            self.geom.is_pinned = should_be_pinned;
            self.set_should_render(true);
        }
    }
    fn scaled_titles(&self, client_id: ClientId) -> &[ScaledTitle] {
        self.frame
            .get(&client_id)
            .filter(|_| !self.borderless)
            .map_or(&[], PaneFrame::scaled_titles)
    }
    fn intercept_mouse_event_on_frame(&mut self, event: &MouseEvent, client_id: ClientId) -> bool {
        if self.position_is_on_frame(&event.position) {
            let relative_position = self.relative_position(&event.position);
            if let MouseEventType::Press = event.event_type
                && let Some(client_frame) = self.frame.get_mut(&client_id)
                && client_frame.clicked_on_pinned(relative_position)
            {
                self.toggle_pinned();
                return true;
            }
        }
        false
    }
    fn reset_logical_position(&mut self) {
        self.geom.logical_position = None;
    }
    fn pane_contents(
        &self,
        client_id: Option<ClientId>,
        get_full_scrollback: bool,
        max_scrollback_lines: Option<usize>,
    ) -> PaneContents {
        // The caller chooses a client: cached grids can belong to watchers or departed clients.
        client_id
            .and_then(|c| self.grids.get(&c))
            .map(|g| g.pane_contents(get_full_scrollback, max_scrollback_lines))
            .unwrap_or_default()
    }
    fn pane_contents_with_ansi(
        &self,
        client_id: Option<ClientId>,
        get_full_scrollback: bool,
        max_scrollback_lines: Option<usize>,
    ) -> PaneContents {
        client_id
            .and_then(|c| self.grids.get(&c))
            .map(|g| g.pane_contents_with_ansi(get_full_scrollback, max_scrollback_lines))
            .unwrap_or_default()
    }
}

impl PluginPane {
    /// Where this client's cursor is in its content, wherever that content is shown.
    fn content_cursor(&self, client: ClientId) -> Option<(usize, usize)> {
        if self.pane_tabs.as_ref().is_some_and(|tabs| {
            tabs.bar_focused.contains(&client) || tabs.tabs[tabs.active].plugin_id != Some(self.pid)
        }) {
            return None;
        }
        // a keyboard selection puts the cursor on the end being moved, so that swapping the
        // ends is visible here too
        self.grids
            .get(&client)
            .and_then(|grid| grid.text_selection_cursor())
            .or_else(|| self.cursor_visibility.get(&client).copied().flatten())
    }
    /// The columns and rows of `client_id`'s content: its own, or the content rect's.
    fn client_logical_size(&self, client_id: ClientId) -> (usize, usize) {
        self.grid_sizes
            .get(&client_id)
            .copied()
            .unwrap_or_else(|| (self.get_content_columns(), self.get_content_rows()))
    }
    /// The hint a failed pane tab shows on the last row of its content.
    fn retry_hint(&self, columns: usize, rows: usize) -> Option<CharacterChunk> {
        let tabs = self
            .pane_tabs
            .as_ref()
            .filter(|_| self.tab_bar_rows() > 0)?;
        let active = &tabs.tabs[tabs.active];
        if active.plugin_id != Some(self.pid)
            || rows == 0
            || !matches!(
                active.state,
                yinz_types::pane_tabs::PaneTabLoadState::Failed(_)
            )
        {
            return None;
        }
        let mut hint: Vec<_> = "r: retry"
            .chars()
            .take(columns)
            .map(crate::panes::TerminalCharacter::new)
            .collect();
        hint.resize(columns, EMPTY_TERMINAL_CHARACTER);
        Some(CharacterChunk::new(
            hint,
            self.get_content_x(),
            self.get_content_y() + rows - 1,
        ))
    }
    fn resize_grids(&mut self) {
        let content_rows = self.get_content_rows();
        let content_columns = self.get_content_columns();
        self.bar_layouts.retain(|client, layout| {
            self.grid_sizes.contains_key(client) || layout.size == (content_columns, content_rows)
        });
        // A client's own size waits for the next render pass, which derives it again.
        for (client, grid) in &mut self.grids {
            if !self.grid_sizes.contains_key(client) {
                grid.change_size(content_rows, content_columns);
            }
        }
        self.set_should_render(true);
    }
    fn set_client_should_render(&mut self, client_id: ClientId, should_render: bool) {
        self.should_render.insert(client_id, should_render);
    }
    fn clear_client_loading_indications(&mut self) {
        self.client_loads.clear();
    }
    /// The plugin-wide indicator's frame, kept out of any grid with a load of its own: the two
    /// indicators would take turns overwriting each other there.
    fn handle_plugin_bytes_for_clients_without_own_load(&mut self, bytes: VteBytes) {
        let client_ids: Vec<ClientId> = self
            .grids
            .keys()
            .filter(|client_id| !self.client_loads.contains_key(client_id))
            .copied()
            .collect();
        for client_id in client_ids {
            self.handle_plugin_bytes(client_id, bytes.clone());
        }
    }
    fn handle_plugin_bytes_for_all_clients(&mut self, bytes: VteBytes) {
        let client_ids: Vec<ClientId> = self.grids.keys().copied().collect();
        for client_id in client_ids {
            self.handle_plugin_bytes(client_id, bytes.clone());
        }
    }
}

#[cfg(test)]
#[path = "./unit/plugin_pane_frame_tests.rs"]
mod frame_tests;

#[cfg(test)]
#[path = "unit/plugin_pane_tests.rs"]
mod tests;
