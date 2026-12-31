//! Scrollback navigation, capture, and editor panes.

use super::Tab;
use crate::panes::PaneId;
use crate::panes::TerminalPane;
use crate::pty::ClientTabIndexOrPaneId;
use crate::pty::PtyInstruction;
use crate::route::NotificationEnd;
use crate::ClientId;
use yinz_bus::scrollback_dump::{new_scrollback_dump_path, remove_scrollback_dump};
use yinz_panes::pane::Pane;
use yinz_panes::pane::TerminalPaneOps;
use yinz_runtime::errors::prelude::*;
use yinz_types::data::Mouse;
use yinz_types::internal_ids::TerminalId;
use yinz_types::pane_size::PaneGeom;
use yinz_types::position::Position;

impl Tab {
    pub fn clear_active_terminal_screen(&mut self, client_id: ClientId) -> Result<()> {
        if let Some(pane_id) = self.get_active_pane_id(client_id) {
            self.clear_screen_for_pane_id(pane_id);
        }
        Ok(())
    }
    pub fn clear_screen_for_pane_id(&mut self, pane_id: PaneId) {
        // Output queued while the pane was scrolled came before the clear. It is parsed rather
        // than dropped, because it can hold more than text: a switch to the alternate screen, or
        // a query the program waits on.
        if let PaneId::Terminal(pid) = pane_id {
            self.flush_pending_vte_events(pid).non_fatal();
        }
        if let Some(term) = self.get_terminal_mut(pane_id) {
            term.clear_screen();
        }
    }
    pub fn capture_screen(
        &self,
        pane_id: PaneId,
        viewer: Option<ClientId>,
        full: bool,
        ansi: bool,
    ) -> Result<String> {
        let pane = self
            .get_pane_with_id(pane_id)
            .context("missing pane for dump")?;
        if let Some(plugin) = pane.plugin_control() {
            let client = viewer.context("a plugin dump requires an attached viewer")?;
            return plugin
                .dump_for_client(client, full, ansi)
                .with_context(|| format!("no screen for plugin {pane_id} and client {client}"));
        }
        if full {
            return Ok(self.full_dump_of(pane, viewer, ansi).0);
        }
        if ansi {
            let term = pane
                .terminal()
                .context("pane does not support ANSI dumps")?;
            Ok(term.dump_screen_with_ansi(false, viewer))
        } else {
            Ok(pane.dump_screen(false, viewer))
        }
    }

    pub fn write_screen_dump(
        &mut self,
        file: Option<String>,
        pane_id: PaneId,
        viewer: Option<ClientId>,
        full: bool,
        ansi: bool,
    ) -> Result<()> {
        let dump = self.capture_screen(pane_id, viewer, full, ansi)?;
        self.os_api
            .write_to_file(dump, file)
            .with_context(|| format!("failed to dump terminal screen for pane {pane_id}"))
    }
    /// A full dump of `pane` and, for a terminal, the line of it to open an editor at.
    ///
    /// Output that is queued because somebody scrolled the pane is part of the dump. It stays
    /// queued for the pane, so that they keep their place.
    fn full_dump_of(
        &self,
        pane: &dyn Pane,
        client_id: Option<ClientId>,
        ansi: bool,
    ) -> (String, Option<usize>) {
        if let Some(term) = pane.terminal() {
            let queued = match pane.pid() {
                PaneId::Terminal(pid) => self.pending_vte_events.get(&pid),
                PaneId::Plugin(_) => None,
            };
            // Dumps preserve application colors and never consume observations.
            let mut bytes = queued
                .into_iter()
                .flatten()
                .filter_map(|event| match event {
                    super::TerminalEvent::Bytes(bytes) => Some(bytes.as_slice()),
                    super::TerminalEvent::Detection(_) => None,
                });
            let dump = term.full_dump_from(&mut bytes, ansi);
            (dump.text, Some(dump.line))
        } else if ansi {
            (String::new(), None)
        } else {
            (pane.dump_screen(true, client_id), None)
        }
    }
    pub fn dump_active_terminal_screen(
        &mut self,
        file: Option<String>,
        client_id: ClientId,
        full: bool,
    ) -> Result<()> {
        self.write_dump_of_active_pane(file, client_id, full, false)
    }
    pub fn dump_with_ansi_active_terminal_screen(
        &mut self,
        file: Option<String>,
        client_id: ClientId,
        full: bool,
    ) -> Result<()> {
        self.write_dump_of_active_pane(file, client_id, full, true)
    }
    fn write_dump_of_active_pane(
        &mut self,
        file: Option<String>,
        client_id: ClientId,
        full: bool,
        ansi: bool,
    ) -> Result<()> {
        if let Some(id) = self.get_active_pane_id(client_id) {
            self.write_screen_dump(file, id, Some(client_id), full, ansi)?;
        }
        Ok(())
    }
    pub fn dump_terminal_screen(
        &mut self,
        file: Option<String>,
        pane_id: PaneId,
        full: bool,
    ) -> Result<()> {
        if self.get_pane_with_id(pane_id).is_some() {
            self.write_screen_dump(file, pane_id, None, full, false)?;
        }
        Ok(())
    }
    pub fn dump_with_ansi_terminal_screen(
        &mut self,
        file: Option<String>,
        pane_id: PaneId,
        full: bool,
    ) -> Result<()> {
        if self.get_pane_with_id(pane_id).is_some() {
            self.write_screen_dump(file, pane_id, None, full, true)?;
        }
        Ok(())
    }
    pub fn get_dump_active_terminal_screen(&mut self, client_id: ClientId, full: bool) -> String {
        self.get_active_pane_id(client_id)
            .and_then(|id| self.capture_screen(id, Some(client_id), full, false).ok())
            .unwrap_or_default()
    }
    pub fn get_dump_with_ansi_active_terminal_screen(
        &mut self,
        client_id: ClientId,
        full: bool,
    ) -> String {
        self.get_active_pane_id(client_id)
            .and_then(|id| self.capture_screen(id, Some(client_id), full, true).ok())
            .unwrap_or_default()
    }
    pub fn get_dump_terminal_screen(&mut self, pane_id: PaneId, full: bool) -> Option<String> {
        self.capture_screen(pane_id, None, full, false).ok()
    }
    pub fn get_dump_with_ansi_terminal_screen(
        &mut self,
        pane_id: PaneId,
        full: bool,
    ) -> Option<String> {
        self.capture_screen(pane_id, None, full, true).ok()
    }
    pub fn edit_scrollback(
        &mut self,
        client_id: ClientId,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        self.edit_active_scrollback(client_id, false, completion_tx)
    }
    pub fn edit_scrollback_raw(
        &mut self,
        client_id: ClientId,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        self.edit_active_scrollback(client_id, true, completion_tx)
    }
    fn edit_active_scrollback(
        &mut self,
        client_id: ClientId,
        ansi: bool,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        let (dump, line_number) = self
            .get_active_pane(client_id)
            .map(|pane| self.full_dump_of(pane, Some(client_id), ansi))
            .unwrap_or_default();
        self.open_scrollback_in_editor(
            dump,
            line_number,
            ClientTabIndexOrPaneId::ClientId(client_id),
            completion_tx,
        )
        .with_context(|| format!("failed to edit scrollback for client {client_id}"))
    }
    pub fn edit_scrollback_for_pane_with_id(
        &mut self,
        pane_id: PaneId,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        self.edit_pane_scrollback(pane_id, false, completion_tx)
    }
    pub fn edit_scrollback_raw_for_pane_with_id(
        &mut self,
        pane_id: PaneId,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        self.edit_pane_scrollback(pane_id, true, completion_tx)
    }
    fn edit_pane_scrollback(
        &mut self,
        pane_id: PaneId,
        ansi: bool,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        if !matches!(pane_id, PaneId::Terminal(_)) {
            return Err(anyhow!(
                "Editing plugin pane scrollback is currently unsupported."
            ));
        }
        self.make_hidden_stack_list_member_visible(pane_id);
        let (dump, line_number) = self
            .get_pane_with_id(pane_id)
            .map(|pane| self.full_dump_of(pane, None, ansi))
            .unwrap_or_default();
        self.open_scrollback_in_editor(
            dump,
            line_number,
            ClientTabIndexOrPaneId::PaneId(pane_id),
            completion_tx,
        )
        .with_context(|| format!("failed to edit scrollback for pane {pane_id:?}"))
    }
    /// Write `dump` to a new private file and ask the pty thread to open it in an editor that
    /// replaces `target` in place. The pty thread owns the file from then on and deletes it
    /// when the editor pane closes.
    fn open_scrollback_in_editor(
        &mut self,
        dump: String,
        line_number: Option<usize>,
        target: ClientTabIndexOrPaneId,
        completion_tx: Option<NotificationEnd>,
    ) -> Result<()> {
        let tmp_dir = self
            .senders
            .context()
            .context("failed to locate the scrollback dump folder")?
            .paths
            .tmp_dir()
            .to_path_buf();
        let file = new_scrollback_dump_path(&tmp_dir);
        if let Err(error) = self
            .os_api
            .write_private_file(dump, &file)
            .context("failed to write scrollback dump")
        {
            // The caller logs this rather than failing the session, so the action's waiter
            // (`yinz action edit-scrollback`) has to hear about it here or it reports success.
            if let Some(mut completion) = completion_tx {
                completion.set_error_message(format!("{error:#}"));
            }
            return Err(error);
        }
        let sent = self
            .senders
            .send_to_pty(PtyInstruction::OpenInPlaceEditor(
                file.clone(),
                line_number,
                target,
                completion_tx,
            ))
            .context("failed to ask for a scrollback editor");
        if sent.is_err() {
            remove_scrollback_dump(&tmp_dir, &file).non_fatal();
        }
        sent
    }
    pub fn scroll_active_terminal_up(&mut self, client_id: ClientId) {
        if let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) {
            scroll_up(&mut **active_pane, 1, Some(client_id));
        }
    }

    pub fn scroll_terminal_up(&mut self, terminal_pane_id: TerminalId) -> Result<()> {
        let pane_id = PaneId::Terminal(terminal_pane_id);
        let err_context = || format!("failed to scroll up pane {pane_id:?}");
        let synthetic_position = Position::new(0, 0);
        let (mouse_sgr, is_alt) = match self.get_terminal(pane_id) {
            Some(pane) => (
                pane.mouse_scroll_up(&synthetic_position),
                pane.is_alternate_mode_active(),
            ),
            None => return Ok(()),
        };
        if let Some(sgr) = mouse_sgr {
            self.write_mouse_to_pane_id(sgr.into_bytes(), pane_id, None)
                .with_context(err_context)?;
        } else if is_alt {
            self.write_to_pane_id(&None, b"\x1b[A".to_vec(), false, pane_id, None, None)
                .with_context(err_context)?;
        } else if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
            scroll_up(&mut **pane, 1, None);
        }
        Ok(())
    }

    pub fn scroll_active_terminal_down(&mut self, client_id: ClientId) -> Result<()> {
        let err_context = || format!("failed to scroll down active pane for client {client_id}");

        if let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id)
            && let Some(raw_fd) = scroll_down(&mut **active_pane, 1, Some(client_id))
        {
            self.process_pending_vte_events(raw_fd)
                .with_context(err_context)?;
        }
        Ok(())
    }

    pub fn scroll_terminal_down(&mut self, terminal_pane_id: TerminalId) -> Result<()> {
        let pane_id = PaneId::Terminal(terminal_pane_id);
        let err_context = || format!("failed to scroll down pane {pane_id:?}");
        let synthetic_position = Position::new(0, 0);
        let (mouse_sgr, is_alt) = match self.get_terminal(pane_id) {
            Some(pane) => (
                pane.mouse_scroll_down(&synthetic_position),
                pane.is_alternate_mode_active(),
            ),
            None => return Ok(()),
        };
        if let Some(sgr) = mouse_sgr {
            self.write_mouse_to_pane_id(sgr.into_bytes(), pane_id, None)
                .with_context(err_context)?;
        } else if is_alt {
            self.write_to_pane_id(&None, b"\x1b[B".to_vec(), false, pane_id, None, None)
                .with_context(err_context)?;
        } else {
            let needs_flush = if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
                scroll_down(&mut **pane, 1, None).is_some()
            } else {
                false
            };
            if needs_flush {
                self.process_pending_vte_events(terminal_pane_id)
                    .with_context(err_context)?;
            }
        }
        Ok(())
    }

    pub fn scroll_active_terminal_up_page(&mut self, client_id: ClientId) {
        if let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) {
            // prevent overflow when row == 0
            let rows = active_pane.rows().max(1).saturating_sub(1);
            let scroll_rows = page_rows(&**active_pane, rows, Some(client_id));
            scroll_up(&mut **active_pane, scroll_rows, Some(client_id));
        }
    }

    pub fn scroll_terminal_page_up(&mut self, terminal_pane_id: TerminalId) {
        if let Some(terminal_pane) = self.get_pane_with_id_mut(PaneId::Terminal(terminal_pane_id)) {
            // prevent overflow when row == 0
            let rows = terminal_pane.rows().max(1).saturating_sub(1);
            let scroll_rows = page_rows(&**terminal_pane, rows, None);
            scroll_up(&mut **terminal_pane, scroll_rows, None);
        }
    }

    pub fn scroll_active_terminal_down_page(&mut self, client_id: ClientId) -> Result<()> {
        let err_context =
            || format!("failed to scroll down one page in active pane for client {client_id}");

        if let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) {
            let scroll_rows = page_rows(
                &**active_pane,
                active_pane.get_content_rows(),
                Some(client_id),
            );
            if let Some(raw_fd) = scroll_down(&mut **active_pane, scroll_rows, Some(client_id)) {
                self.process_pending_vte_events(raw_fd)
                    .with_context(err_context)?;
            }
        }
        Ok(())
    }

    pub fn scroll_terminal_page_down(&mut self, terminal_pane_id: TerminalId) {
        if let Some(terminal_pane) = self.get_pane_with_id_mut(PaneId::Terminal(terminal_pane_id)) {
            let scroll_rows = page_rows(&**terminal_pane, terminal_pane.get_content_rows(), None);
            if let Some(raw_fd) = scroll_down(&mut **terminal_pane, scroll_rows, None) {
                self.process_pending_vte_events(raw_fd).non_fatal()
            }
        }
    }

    pub fn scroll_active_terminal_up_half_page(&mut self, client_id: ClientId) {
        if let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) {
            // prevent overflow when row == 0
            let rows = active_pane.rows().max(1).saturating_sub(1);
            let scroll_rows = half_page_rows(&**active_pane, rows, Some(client_id));
            scroll_up(&mut **active_pane, scroll_rows, Some(client_id));
        }
    }

    pub fn scroll_active_terminal_down_half_page(&mut self, client_id: ClientId) -> Result<()> {
        let err_context =
            || format!("failed to scroll down half a page in active pane for client {client_id}");

        if let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) {
            let rows = active_pane.rows().max(1) - 1;
            let scroll_rows = half_page_rows(&**active_pane, rows, Some(client_id));
            if let Some(raw_fd) = scroll_down(&mut **active_pane, scroll_rows, Some(client_id)) {
                self.process_pending_vte_events(raw_fd)
                    .with_context(err_context)?;
            }
        }
        Ok(())
    }

    pub fn scroll_active_terminal_to_bottom(&mut self, client_id: ClientId) -> Result<()> {
        if let Some(id) = self.get_active_pane_id(client_id) {
            self.clear_terminal_scroll(id)?;
        }
        Ok(())
    }

    pub fn scroll_terminal_to_bottom(&mut self, terminal_pane_id: TerminalId) {
        self.clear_terminal_scroll(PaneId::Terminal(terminal_pane_id))
            .map(|_| ())
            .non_fatal();
    }

    pub fn scroll_active_terminal_to_previous_prompt(&mut self, client_id: ClientId) {
        if let Some(term) = self
            .get_active_pane_or_floating_pane_mut(client_id)
            .and_then(|active_pane| active_pane.terminal_mut())
        {
            term.scroll_to_previous_prompt(client_id);
        }
    }

    pub fn scroll_active_terminal_to_next_prompt(&mut self, client_id: ClientId) {
        self.move_active_viewport(client_id, |term| term.scroll_to_next_prompt(client_id));
    }

    /// Run an operation that can bring the active terminal to the bottom, where its queued output
    /// belongs on screen.
    pub(super) fn move_active_viewport(
        &mut self,
        client_id: ClientId,
        operation: impl FnOnce(&mut dyn TerminalPaneOps),
    ) {
        let Some(active_pane) = self.get_active_pane_or_floating_pane_mut(client_id) else {
            return;
        };
        let pane_id = active_pane.pid();
        if let Some(term) = active_pane.terminal_mut() {
            operation(term);
            self.feed_queue_at_bottom(pane_id).non_fatal();
        }
    }

    pub fn select_command_at_scroll_position(&mut self, client_id: ClientId) {
        if let Some(term) = self
            .get_active_pane_or_floating_pane_mut(client_id)
            .and_then(|active_pane| active_pane.terminal_mut())
        {
            term.select_command_at_scroll_position(client_id);
        }
    }

    pub(super) fn new_scrollback_editor_pane(&self, pid: TerminalId) -> TerminalPane {
        let next_terminal_position = self.get_next_terminal_position();
        let mut new_pane = TerminalPane::new(
            pid,
            PaneGeom::default(),
            /* the initial size is set later */ self.style,
            next_terminal_position,
            String::new(),
            None,
            None,
            None,
            &self.pane_environment(),
        );
        if let Some(supported) = self.kitty_host_support {
            new_pane.update_kitty_host_support(supported);
        }
        if let Some(supported) = self.sixel_host_support {
            new_pane.update_sixel_host_support(supported);
        }
        new_pane.update_name("EDITING SCROLLBACK"); // we do this here and not in the
                                                    // constructor so it won't be overrided
                                                    // by the editor
        new_pane
    }
    pub(super) fn insert_scrollback_editor_replaced_pane(
        &mut self,
        replaced_pane: Box<dyn Pane>,
        terminal_pane_id: TerminalId,
    ) {
        let is_scrollback_editor = true;
        let lent = false;
        self.suppress_pane_behind(
            replaced_pane,
            PaneId::Terminal(terminal_pane_id),
            is_scrollback_editor,
            lent,
        );
    }

    // --- Pane-targeting CLI methods ---
    pub fn scroll_up_by_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
            try_scroll_up(&mut **pane, 1, None)?;
        }
        Ok(())
    }
    pub fn scroll_down_by_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        if let Some(pane) = self.get_pane_with_id_mut(pane_id)
            && let Some(raw_fd) = try_scroll_down(&mut **pane, 1, None)?
        {
            self.process_pending_vte_events(raw_fd)?;
        }
        Ok(())
    }
    pub fn scroll_to_top_by_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        if let Some(term) = self.get_terminal_mut(pane_id) {
            term.clear_scroll();
            // Stops at the top.
            term.scroll_up(usize::MAX);
        }
        // Without history the top is the bottom.
        self.feed_queue_at_bottom(pane_id)
    }
    pub fn scroll_to_bottom_by_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        self.clear_terminal_scroll(pane_id).map(|_| ())
    }
    pub fn page_scroll_up_by_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
            let rows = pane.rows().max(1).saturating_sub(1);
            let scroll_rows = page_rows(&**pane, rows, None);
            try_scroll_up(&mut **pane, scroll_rows, None)?;
        }
        Ok(())
    }
    pub fn page_scroll_down_by_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
            let scroll_rows = page_rows(&**pane, pane.get_content_rows(), None);
            if let Some(raw_fd) = try_scroll_down(&mut **pane, scroll_rows, None)? {
                self.process_pending_vte_events(raw_fd)?;
            }
        }
        Ok(())
    }
    pub fn half_page_scroll_up_by_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
            let rows = pane.rows().max(1).saturating_sub(1);
            let scroll_rows = half_page_rows(&**pane, rows, None);
            try_scroll_up(&mut **pane, scroll_rows, None)?;
        }
        Ok(())
    }
    pub fn half_page_scroll_down_by_pane_id(&mut self, pane_id: PaneId) -> Result<()> {
        if let Some(pane) = self.get_pane_with_id_mut(pane_id) {
            let rows = pane.rows().max(1).saturating_sub(1);
            let scroll_rows = half_page_rows(&**pane, rows, None);
            if let Some(raw_fd) = try_scroll_down(&mut **pane, scroll_rows, None)? {
                self.process_pending_vte_events(raw_fd)?;
            }
        }
        Ok(())
    }
}

/// A page of `rows`, or fewer where the pane shows less: its frame and headers take rows, and
/// larger text leaves the grid with fewer than there is room for. A longer page would pass over
/// rows nobody saw.
fn page_rows(pane: &dyn Pane, rows: usize, client: Option<ClientId>) -> usize {
    let own = client.and_then(|client| pane.client_grid_size(client));
    let grid = own.map_or(usize::MAX, |(_, rows)| rows);
    rows.min(grid).min(pane.logical_size().1)
}

/// Half of [`page_rows`]. Half a page of one row is that row, or it would not scroll.
fn half_page_rows(pane: &dyn Pane, rows: usize, client: Option<ClientId>) -> usize {
    let page = page_rows(pane, rows, client);
    (page / 2).max(page.min(1))
}

fn scroll_up(pane: &mut dyn Pane, count: usize, client: Option<ClientId>) {
    try_scroll_up(pane, count, client).non_fatal();
}

fn try_scroll_up(pane: &mut dyn Pane, count: usize, client: Option<ClientId>) -> Result<()> {
    if let Some(terminal) = pane.terminal_mut() {
        terminal.scroll_up(count);
    } else if let Some(plugin) = pane.plugin_control() {
        plugin.send_mouse(Mouse::ScrollUp(count), client)?;
    }
    Ok(())
}

/// A terminal at the bottom can consume its queued PTY output.
fn scroll_down(pane: &mut dyn Pane, count: usize, client: Option<ClientId>) -> Option<TerminalId> {
    try_scroll_down(pane, count, client)
        .to_log()
        .unwrap_or_default()
}

fn try_scroll_down(
    pane: &mut dyn Pane,
    count: usize,
    client: Option<ClientId>,
) -> Result<Option<TerminalId>> {
    let id = pane.pid();
    if let Some(terminal) = pane.terminal_mut() {
        terminal.scroll_down(count);
        if !terminal.is_scrolled()
            && let PaneId::Terminal(id) = id
        {
            return Ok(Some(id));
        }
    } else if let Some(plugin) = pane.plugin_control() {
        plugin.send_mouse(Mouse::ScrollDown(count), client)?;
    }
    Ok(None)
}
