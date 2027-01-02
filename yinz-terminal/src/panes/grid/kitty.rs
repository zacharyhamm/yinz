//! Kitty graphics state and the grid's side of the protocol: placements, their anchors in
//! the text, unicode placeholders and APC commands. The protocol engine itself is in
//! `yinz-terminal-graphics`; see its `kitty_graphics/CLAUDE.md`.

use std::collections::HashSet;

use super::{
    kitty_image_id_from_colour, Grid, KittyApcEffect, KittyPlaceholderRun, KittyRowSnapshot,
    ResolvedPlaceholderCell, Row,
};
use crate::panes::kitty_graphics::{
    format_kitty_error, format_kitty_reply, KittyAction, KittyCommand, KittyCommandParser,
    KittyError, KittyErrorCode, KittyGrid, KittyHostSupport, KittyPlacement, KittyReplyData,
    KittyRowsBelowTheViewport, KittyVerticalAnchor, PLACEHOLDER,
};
use crate::panes::sixel::PixelRect;

/// The grid's kitty graphics state: placed images, the APC parser and what the attached
/// terminal supports.
pub(super) struct KittyState {
    pub(super) grid: KittyGrid,
    pub(super) parser: KittyCommandParser,
    pub(super) host_support: KittyHostSupport,
}

impl Grid {
    pub(super) fn kitty_canonical_line_starts(&self) -> Vec<usize> {
        let mut starts = Vec::new();
        for (wrapped_row, row) in self
            .lines_above
            .iter()
            .chain(self.viewport.iter())
            .chain(self.lines_below.iter())
            .enumerate()
        {
            if row.is_canonical {
                starts.push(wrapped_row);
            }
        }
        starts
    }
    pub(super) fn kitty_anchor_from_pixel_y(
        pixel_y: isize,
        cell_height: isize,
        starts: &[usize],
    ) -> KittyVerticalAnchor {
        let wrapped_row = pixel_y.div_euclid(cell_height);
        let canonical_line = match starts.binary_search(&wrapped_row.max(0).try_into().unwrap_or(0))
        {
            Ok(index) => index,
            Err(index) => index.saturating_sub(1),
        };
        let line_start_px = *starts.get(canonical_line).unwrap_or(&0) as isize * cell_height;
        KittyVerticalAnchor {
            canonical_line,
            offset_px_from_line_start: pixel_y - line_start_px,
        }
    }
    pub(super) fn kitty_pixel_y_from_anchor(
        anchor: &KittyVerticalAnchor,
        cell_height: isize,
        starts: &[usize],
    ) -> Option<isize> {
        starts
            .get(anchor.canonical_line)
            .map(|line_start| *line_start as isize * cell_height + anchor.offset_px_from_line_start)
    }
    /// Rebuild the placements that unicode placeholder cells stand for.
    ///
    /// Spec, "Unicode placeholders": a virtual placement is a prototype, and the cells printing
    /// [`PLACEHOLDER`] are what instantiate it. Each cell names an image through its foreground
    /// colour, a placement of that image through its underline colour, and its own row and column
    /// within the image through combining marks - inheriting any of the three from the cell to its
    /// left when it does not spell them out.
    ///
    /// Derived wholesale from the viewport rather than maintained incrementally: the cells *are*
    /// the placement, so erasing a line, scrolling, resizing and reflowing all fall out correctly
    /// with no hook in any of them. Costs nothing until a client actually creates a virtual
    /// placement, which is the gate on the first line.
    pub(super) fn kitty_refresh_placeholder_placements(&mut self) {
        // Relative placements are re-derived here too: their parents move with the grid, and a
        // virtual parent's position comes from the placeholder cells this rebuilds.
        if !self.kitty.grid.has_virtual_placements() {
            if let Some(cell) = *self.character_cell_size.borrow() {
                self.kitty.grid.resolve_relative_placements(cell);
            }
            return;
        }
        let cell = match *self.character_cell_size.borrow() {
            Some(cell) => cell,
            None => return,
        };
        let runs = self.kitty_placeholder_runs();
        let starts = self.kitty_canonical_line_starts();
        let scrollback_rows = self.lines_above.len();
        let mut live_uids = HashSet::with_capacity(runs.len());
        let mut derived = Vec::with_capacity(runs.len());
        for run in runs {
            // The raster is already fitted to the whole `c` x `r` box. Crop at cell
            // boundaries, matching the screen positions below; dividing it into `r`
            // equal strips would leave gaps whenever the fitted height is smaller.
            let (fit_w, fit_h) = run.fitted_px;
            let slice_x = run.column_in_image as usize * cell.width;
            let slice_y = run.row_in_image as usize * cell.height;
            let end_x = ((run.column_in_image as usize + run.span) * cell.width).min(fit_w);
            let end_y = ((run.row_in_image as usize + 1) * cell.height).min(fit_h);
            if slice_x >= end_x || slice_y >= end_y {
                continue;
            }
            let slice_w = end_x - slice_x;
            let slice_h = end_y - slice_y;
            let key = (
                run.image_id,
                run.placement_id,
                scrollback_rows + run.screen_row,
                run.screen_column,
            );
            live_uids.insert(key);
            let placement_uid = self.kitty.grid.placeholder_uid(key);
            let display_rect = PixelRect {
                x: run.screen_column * cell.width,
                y: ((scrollback_rows + run.screen_row) * cell.height) as isize,
                width: slice_w,
                height: slice_h,
            };
            let vertical_anchor =
                Self::kitty_anchor_from_pixel_y(display_rect.y, cell.height as isize, &starts);
            derived.push(KittyPlacement {
                image_id: run.image_id,
                placement_id: run.placement_id,
                placement_uid,
                internal_id: run.internal_id,
                display_rect,
                position_cell_size: cell,
                source_rect: PixelRect {
                    x: slice_x,
                    y: slice_y as isize,
                    width: slice_w,
                    height: slice_h,
                },
                emit_x: slice_x,
                emit_y: slice_y,
                scaled_px: Some(run.fitted_px),
                dest_cells: (run.span as u16, 1),
                variant_key: run.variant_key,
                cell_offset: (0, 0),
                placed_offset: Default::default(),
                z_index: run.z_index,
                vertical_anchor,
                is_placeholder: true,
                relative_to: None,
            });
        }
        self.kitty.grid.retain_placeholder_uids(&live_uids);
        self.kitty.grid.set_placeholder_placements(derived);
        self.kitty.grid.resolve_relative_placements(cell);
    }
    /// Walk the viewport and coalesce adjacent placeholder cells into the runs each of which
    /// becomes one placement. A run is broken by anything that is not the next column of the same
    /// row of the same placement - a gap, a different image, a jump in the image column.
    pub(super) fn kitty_placeholder_runs(&self) -> Vec<KittyPlaceholderRun> {
        let mut runs: Vec<KittyPlaceholderRun> = Vec::new();
        for (screen_row, row) in self.viewport.iter().enumerate() {
            let mut previous: Option<ResolvedPlaceholderCell> = None;
            for screen_column in 0..self.width {
                let resolved = self.kitty_resolve_placeholder_cell(row, screen_column, &previous);
                if let Some(cell) = &resolved {
                    {
                        let continues_the_run = previous
                            .as_ref()
                            .zip(runs.last())
                            .map(|(previous, run)| {
                                previous.image_id == cell.image_id
                                    && previous.placement_id == cell.placement_id
                                    && previous.row_in_image == cell.row_in_image
                                    && previous.column_in_image + 1 == cell.column_in_image
                                    && run.screen_row == screen_row
                                    && run.screen_column + run.span == screen_column
                            })
                            .unwrap_or(false);
                        if continues_the_run {
                            if let Some(run) = runs.last_mut() {
                                run.span += 1;
                            }
                        } else if let Some(virtual_placement) = self
                            .kitty
                            .grid
                            .virtual_placements()
                            .iter()
                            .find(|candidate| {
                                candidate.image_id == cell.image_id
                                    && candidate.placement_id == cell.placement_id
                            })
                        {
                            runs.push(KittyPlaceholderRun {
                                image_id: cell.image_id,
                                placement_id: cell.placement_id,
                                internal_id: virtual_placement.internal_id,
                                variant_key: virtual_placement.variant_key(),
                                fitted_px: virtual_placement.fitted_px,
                                z_index: virtual_placement.z_index,
                                row_in_image: cell.row_in_image,
                                column_in_image: cell.column_in_image,
                                screen_row,
                                screen_column,
                                span: 1,
                            });
                        }
                    }
                }
                previous = resolved;
            }
        }
        runs
    }
    /// Decode one cell, if it is a placeholder naming a virtual placement that exists.
    ///
    /// A stale placeholder left in the scrollback must not conjure up whatever image happens to
    /// hold its id now, so a cell whose image is unknown resolves to nothing.
    pub(super) fn kitty_resolve_placeholder_cell(
        &self,
        row: &Row,
        screen_column: usize,
        previous: &Option<ResolvedPlaceholderCell>,
    ) -> Option<ResolvedPlaceholderCell> {
        let character = row.character_at(screen_column)?;
        if character.character != PLACEHOLDER {
            return None;
        }
        let foreground = character.styles.foreground;
        let underline_colour = character.styles.underline_color;
        let mark = row.placeholder_mark_at(screen_column).unwrap_or_default();
        // Spec: "If no diacritics are present, and the previous placeholder cell has the same
        // foreground and underline colors, then the row of the current cell will be the row of the
        // cell to the left, the column will be the column of the cell to the left plus one, and
        // the most significant image ID byte will be the most significant image ID byte of the
        // cell to the left."
        let inherited = previous.as_ref().filter(|previous| {
            previous.foreground == foreground && previous.underline_colour == underline_colour
        });
        let row_in_image = mark
            .row_in_image
            .or_else(|| inherited.map(|previous| previous.row_in_image))?;
        let column_in_image = match mark.column_in_image {
            Some(column) => column,
            // A cell with only a row mark takes the next column of that row.
            None => inherited
                .filter(|previous| previous.row_in_image == row_in_image)
                .map(|previous| previous.column_in_image + 1)?,
        };
        let id_most_significant_byte = mark
            .id_most_significant_byte
            .or_else(|| inherited.map(|previous| previous.id_most_significant_byte))
            .unwrap_or(0);
        let image_id = kitty_image_id_from_colour(foreground)?
            | ((id_most_significant_byte as u32 & 0xff) << 24);
        // Spec: "You can also specify a placement ID using the underline color (if it's omitted or
        // zero, the terminal may choose any virtual placement of the given image)."
        let requested_placement_id = kitty_image_id_from_colour(underline_colour).unwrap_or(0);
        let placement_id = self
            .kitty
            .grid
            .virtual_placements()
            .iter()
            .find(|candidate| {
                candidate.image_id == image_id
                    && (requested_placement_id == 0
                        || candidate.placement_id == requested_placement_id)
            })
            .map(|candidate| candidate.placement_id)?;
        Some(ResolvedPlaceholderCell {
            image_id,
            placement_id,
            row_in_image,
            column_in_image,
            id_most_significant_byte,
            foreground,
            underline_colour,
        })
    }
    pub(super) fn kitty_rows_below_the_viewport(&self) -> Option<KittyRowsBelowTheViewport> {
        if self.lines_below.is_empty() {
            None
        } else {
            let first_row = self.lines_above.len() + self.viewport.len();
            Some(KittyRowsBelowTheViewport {
                first_row,
                total_rows: first_row + self.lines_below.len(),
            })
        }
    }
    pub(super) fn kitty_settle_placements_below_the_viewport(&mut self) -> bool {
        let rows_below_the_viewport = self.kitty_rows_below_the_viewport();
        self.kitty
            .grid
            .settle_placements_below_the_viewport(rows_below_the_viewport)
    }
    /// Rows moved, so every placement's canonical-line anchor may be out of date. Pixel positions
    /// stay authoritative and are already adjusted by whatever moved the rows, so the anchors are
    /// only marked stale here and rederived by [`Self::kitty_ensure_anchors`] when something
    /// reads them. That keeps line feeds and scrollback scrolling from walking the whole grid.
    ///
    /// Settling placements below the viewport compares the previous rows-below frame with the
    /// current one, so it has to stay eager at every call site.
    pub(super) fn kitty_invalidate_anchors(&mut self) {
        self.kitty_settle_placements_below_the_viewport();
        if self.kitty.grid.placement_count() > 0 {
            self.kitty.grid.mark_anchors_stale();
        }
    }
    /// Rederive every placement's anchor from its pixel position if the anchors are stale. Run
    /// before anything reads `vertical_anchor`.
    pub(super) fn kitty_ensure_anchors(&mut self) {
        if !self.kitty.grid.anchors_stale() {
            return;
        }
        if self.kitty.grid.placement_count() == 0 {
            self.kitty.grid.clear_anchors_stale();
            return;
        }
        let cell_height = match *self.character_cell_size.borrow() {
            Some(cell) => cell.height as isize,
            // Without a cell size there is no pixel row to derive from; stay stale until the host
            // supplies one.
            None => return,
        };
        // An empty list (a viewport made only of continuation rows after `ESC[3J`) anchors every
        // placement to the top of the grid: line 0 at row 0, offset by its pixel row. That is the
        // canonical line `change_size` makes of the first viewport row when the width changes.
        let starts = self.kitty_canonical_line_starts();
        for placement in self.kitty.grid.placements_mut() {
            placement.vertical_anchor =
                Self::kitty_anchor_from_pixel_y(placement.display_rect.y, cell_height, &starts);
        }
        self.kitty.grid.note_anchors_rebuilt();
    }
    pub(super) fn kitty_reproject_all_from_anchor(&mut self) {
        let rows_below_the_viewport = self.kitty_rows_below_the_viewport();
        self.kitty
            .grid
            .note_rows_below_the_viewport(rows_below_the_viewport);
        if self.kitty.grid.placement_count() == 0 {
            return;
        }
        let cell_height = match *self.character_cell_size.borrow() {
            Some(cell) => cell.height as isize,
            None => return,
        };
        // `change_size` derives the anchors from the pre-reflow pixels before it rewraps any row.
        // Deriving them here, from post-reflow pixels, would be wrong.
        debug_assert!(
            !self.kitty.grid.anchors_stale(),
            "kitty anchors must be derived before the reflow that reprojects them"
        );
        let starts = self.kitty_canonical_line_starts();
        let line_count = starts.len();
        self.kitty
            .grid
            .retain_placements(|placement| placement.vertical_anchor.canonical_line < line_count);
        for placement in self.kitty.grid.placements_mut() {
            if let Some(pixel_y) =
                Self::kitty_pixel_y_from_anchor(&placement.vertical_anchor, cell_height, &starts)
            {
                placement.display_rect.y = pixel_y;
                placement.position_cell_size.height = cell_height as usize;
            }
        }
    }

    pub(super) fn kitty_row_snapshot(&mut self) -> KittyRowSnapshot {
        self.kitty_settle_placements_below_the_viewport();
        KittyRowSnapshot {
            lines_above_len: self.lines_above.len(),
            front_drops: self.kitty.grid.front_drops(),
            merged_rows: self.kitty.grid.merged_rows(),
            split_rows: self.kitty.grid.split_rows(),
        }
    }
    pub(super) fn kitty_region_scroll(
        &mut self,
        region_top: usize,
        region_bottom: usize,
        n: isize,
        before: KittyRowSnapshot,
        preserve_above_region_top: bool,
    ) {
        let cell_size = { *self.character_cell_size.borrow() };
        if let Some(character_cell_size) = cell_size {
            let cell_h = character_cell_size.height as isize;
            let already_shifted_rows = (self.kitty.grid.front_drops() - before.front_drops)
                as isize
                + (self.kitty.grid.merged_rows() - before.merged_rows) as isize
                - (self.kitty.grid.split_rows() - before.split_rows) as isize;
            let la_delta = (self.lines_above.len() as isize - before.lines_above_len as isize)
                + already_shifted_rows;
            let la_delta_px = la_delta * cell_h;
            let viewport_top_row = before.lines_above_len as isize - already_shifted_rows;
            let region_top_px = (viewport_top_row + region_top as isize) * cell_h;
            let region_bottom_px = (viewport_top_row + region_bottom as isize + 1) * cell_h;
            let viewport_top_px = viewport_top_row * cell_h;
            self.kitty.grid.apply_region_scroll(
                region_top_px,
                region_bottom_px,
                n * cell_h,
                la_delta_px,
                viewport_top_px,
                preserve_above_region_top,
            );
            self.kitty
                .grid
                .note_rows_below_the_viewport_shifted(la_delta);
            self.kitty_invalidate_anchors();
        }
    }

    pub(super) fn advance_cursor_after_kitty_placement(
        &mut self,
        cols: usize,
        rows: usize,
    ) -> KittyApcEffect {
        self.cursor_before_shrink = None;
        let cursor_before = (self.cursor.x, self.cursor.y);
        let mut down_steps = rows.saturating_sub(1);
        let target_x = self.cursor.x + cols;
        if target_x >= self.width {
            self.cursor.x = 0;
            down_steps += 1;
        } else {
            self.cursor.x = target_x;
        }
        let mut scrolled = false;
        for _ in 0..down_steps {
            scrolled |= self.add_canonical_line();
        }
        if scrolled || (self.cursor.x, self.cursor.y) != cursor_before {
            KittyApcEffect::CursorOrTextChanged
        } else {
            KittyApcEffect::Unchanged
        }
    }
    pub fn handle_kitty_apc(&mut self, raw: &[u8]) -> Option<Result<KittyApcEffect, KittyError>> {
        if !self.kitty.host_support.protocol_is_enabled() {
            return None;
        }
        self.kitty.grid.note_command_handled();
        let parsed = self.kitty.parser.parse(raw)?;
        let (result, was_query) = match parsed {
            Ok(command) => {
                let was_query = command.action == KittyAction::Query;
                (self.execute_kitty_command(command), was_query)
            },
            Err(e) => (Err(e), false),
        };
        let reply_bytes = match &result {
            Ok((reply, _)) => format_kitty_reply(reply, was_query),
            Err(error) => format_kitty_error(error),
        };
        if let Some(reply_bytes) = reply_bytes {
            self.pending_messages_to_pty.push(reply_bytes);
        }
        Some(result.map(|(_, effect)| effect))
    }
    /// A graphics command ended without its terminator: whatever sent it was interrupted. Nothing
    /// continues a chunked upload that it was part of, so the next command starts a new one.
    pub fn abandon_kitty_apc(&mut self) {
        self.kitty.parser.abort_pending();
    }
    /// Refuse a command longer than the interceptor captures, given its control data.
    pub fn reject_oversized_kitty_apc(&mut self, control: &[u8]) {
        if !self.kitty.host_support.protocol_is_enabled() {
            return;
        }
        let error = self.kitty.parser.reject_oversized(control);
        log::warn!(
            "discarded an oversized kitty graphics command: image={:?} number={:?}",
            error.image_id,
            error.image_number
        );
        // A client that names no image does not wait for an answer.
        if (error.image_id.is_some() || error.image_number.is_some())
            && let Some(reply) = format_kitty_error(&error)
        {
            self.pending_messages_to_pty.push(reply);
        }
    }
    pub(super) fn execute_kitty_command(
        &mut self,
        mut command: KittyCommand,
    ) -> Result<(KittyReplyData, KittyApcEffect), KittyError> {
        let reply = match command.action {
            KittyAction::Query => {
                if self.kitty.host_support.host_supports_graphics() {
                    Ok(KittyReplyData::from_command(&command))
                } else {
                    Err(KittyError {
                        code: KittyErrorCode::Enotsupported,
                        message: "kitty graphics not supported by host terminal".to_owned(),
                        image_id: command.image_id,
                        image_number: command.image_number,
                        placement_id: command.placement_id,
                        quiet: command.quiet,
                    })
                }
            },
            KittyAction::Delete => {
                let cursor_cell = (self.cursor.x, self.cursor.y);
                let viewport_cells = (self.width, self.height);
                let scrollback_rows = self.lines_above.len();
                let result =
                    self.kitty
                        .grid
                        .delete(&command, cursor_cell, viewport_cells, scrollback_rows);
                self.mark_for_rerender();
                result.map(|_| KittyReplyData::from_command(&command))
            },
            KittyAction::Frame => {
                let image = match command.image.take() {
                    Some(image) => image,
                    None => {
                        return Err(KittyError {
                            code: KittyErrorCode::Einval,
                            message: "missing frame data".to_owned(),
                            image_id: command.image_id,
                            image_number: command.image_number,
                            placement_id: command.placement_id,
                            quiet: command.quiet,
                        });
                    },
                };
                let frame_number = self.kitty.grid.transmit_frame(&command, image)?;
                self.image_updated = true;
                self.mark_for_rerender();
                Ok(KittyReplyData {
                    frame_number: Some(frame_number),
                    ..KittyReplyData::from_command(&command)
                })
            },
            KittyAction::Animate | KittyAction::Compose => {
                if command.action == KittyAction::Animate {
                    self.kitty.grid.animate(&command)?;
                } else {
                    self.kitty.grid.compose_frames(&command)?;
                }
                // Making a frame current, or composing onto the one that is, changes the pixels
                // behind every placement of the image.
                self.image_updated = true;
                self.mark_for_rerender();
                Ok(KittyReplyData::from_command(&command))
            },
            KittyAction::Transmit => {
                let image = match command.image.take() {
                    Some(image) => image,
                    None => {
                        return Err(KittyError {
                            code: KittyErrorCode::Einval,
                            message: "missing image data".to_owned(),
                            image_id: command.image_id,
                            image_number: command.image_number,
                            placement_id: command.placement_id,
                            quiet: command.quiet,
                        });
                    },
                };
                let placements_before = self.kitty.grid.placement_count();
                match self.kitty.grid.transmit(&command, image) {
                    Ok(assigned_id) => {
                        if self.kitty.grid.placement_count() != placements_before {
                            self.mark_for_rerender();
                        }
                        Ok(KittyReplyData {
                            image_id: Some(assigned_id),
                            image_number: command.image_number,
                            placement_id: command.placement_id,
                            frame_number: None,
                            quiet: command.quiet,
                        })
                    },
                    Err(e) => Err(e),
                }
            },
            KittyAction::TransmitAndDisplay | KittyAction::Display => {
                let placements_before = self.kitty.grid.placement_count();
                let resolved = if command.action == KittyAction::TransmitAndDisplay {
                    match command.image.take() {
                        Some(image) => self.kitty.grid.transmit(&command, image).map(|id| {
                            let internal = *self
                                .kitty
                                .grid
                                .pane_image_id_map()
                                .get(&id)
                                .expect("freshly transmitted image is mapped");
                            (id, internal)
                        }),
                        None => Err(KittyError {
                            code: KittyErrorCode::Einval,
                            message: "missing image data".to_owned(),
                            image_id: command.image_id,
                            image_number: command.image_number,
                            placement_id: command.placement_id,
                            quiet: command.quiet,
                        }),
                    }
                } else {
                    self.kitty.grid.resolve_display_target(&command)
                };
                let (pane_image_id, internal) = resolved?;
                if self.kitty.grid.placement_count() != placements_before {
                    // The old image was retired even if placing its replacement fails.
                    self.mark_for_rerender();
                }
                // A relative placement can name a virtual parent, whose position exists only as
                // the placeholder cells standing for it. Those are derived from the grid on
                // demand, so they have to be up to date before the parent can be resolved.
                if command.is_relative() {
                    self.kitty_refresh_placeholder_placements();
                }
                let cell = *self.character_cell_size.borrow();
                // Virtual placements have no cursor anchor. Retain their source and requested
                // dimensions even before the host has supplied pixel geometry.
                let cursor_px = self.current_cursor_pixel_coordinates().unwrap_or((0, 0));
                // A placeholder: the invalidation below marks the new placement's anchor stale,
                // and it is derived from its pixel position before anything reads it.
                let vertical_anchor = KittyVerticalAnchor {
                    canonical_line: 0,
                    offset_px_from_line_start: 0,
                };
                let dest_cells = self.kitty.grid.place(
                    pane_image_id,
                    internal,
                    &command,
                    cursor_px,
                    cell,
                    vertical_anchor,
                )?;
                // `None` covers virtual placements, which draw nothing until placeholder
                // cells instantiate them, and relative placements, which use their parent
                // as the anchor. Neither advances the cursor.
                let effect = if let Some((cols, rows)) = dest_cells
                    && !command.suppress_cursor_movement
                {
                    self.advance_cursor_after_kitty_placement(cols as usize, rows as usize)
                } else {
                    KittyApcEffect::Unchanged
                };
                self.kitty_invalidate_anchors();
                // read_changes collects the complete Kitty placement list independently
                // of text damage. Updating pixels alone leaves all retained rows valid.
                if matches!(effect, KittyApcEffect::CursorOrTextChanged) {
                    self.render_full_viewport();
                }
                self.image_updated = true;
                self.mark_for_rerender();
                return Ok((
                    KittyReplyData {
                        image_id: Some(pane_image_id),
                        image_number: command.image_number,
                        placement_id: command.placement_id,
                        frame_number: None,
                        quiet: command.quiet,
                    },
                    effect,
                ));
            },
        }?;
        Ok((reply, KittyApcEffect::Unchanged))
    }
    pub fn kitty_commands_handled(&self) -> u64 {
        self.kitty.grid.commands_handled()
    }
    /// Placements resolve lazily: unicode placeholder cells are read out of the grid on demand
    /// rather than tracked as they are printed, so both of these refresh before answering.
    pub fn kitty_placement_count(&mut self) -> usize {
        self.kitty_refresh_placeholder_placements();
        self.kitty.grid.placement_count()
    }
    pub fn kitty_placements(&mut self) -> &[KittyPlacement] {
        self.kitty_refresh_placeholder_placements();
        self.kitty_ensure_anchors();
        self.kitty.grid.placements()
    }
}
