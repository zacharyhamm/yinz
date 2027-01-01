//! CSI terminal modes, cursor controls, and device reports.

use super::{AlternateScreenState, AnsiCode, Grid, MouseMode, MouseTracking, Row, RowEntry};
use crate::panes::terminal_character::Cursor;
use crate::panes::terminal_character::CursorShape;
use crate::panes::terminal_character::EMPTY_TERMINAL_CHARACTER;
use std::collections::VecDeque;
use vte::{Params, ParamsIter};
use yinz_runtime::consts::VERSION;
use yinz_runtime::shared::version_number;
use yinz_types::structured_render::ButtonCell;
use yinz_types::ui_components::{BUTTON_MARK_END, BUTTON_MARK_PRESSED, BUTTON_MARK_RAISED};

/// The next CSI parameter, or `default` when it is missing or 0: the rule most CSI sequences
/// read their numeric parameters by.
fn next_param_or(params_iter: &mut ParamsIter<'_>, default: u16) -> usize {
    params_iter
        .next()
        .map(|param| param[0])
        .filter(|&param| param != 0)
        .unwrap_or(default) as usize
}

impl Grid {
    /// Marks the text after the cursor as part of a button, or ends the mark. See
    /// [`yinz_types::ui_components::mark_button`].
    fn mark_button(&mut self, params: &mut ParamsIter<'_>) {
        let pressed = match next_param_or(params, BUTTON_MARK_END) as u16 {
            BUTTON_MARK_RAISED => Some(false),
            BUTTON_MARK_PRESSED => Some(true),
            _ => None,
        };
        let joined = next_param_or(params, 0) == 1;
        let button = pressed.map(|pressed| {
            // A button that touches this one must not look like a part of it.
            let left = self
                .cursor
                .x
                .checked_sub(1)
                .and_then(|x| self.get_character_at(x, self.cursor.y))
                .and_then(|character| character.styles.button);
            ButtonCell {
                pressed,
                alternate: left.is_some_and(|left| !left.alternate),
                joined,
            }
        });
        self.cursor
            .pending_styles
            .update(|styles| styles.button = button);
    }

    // Colored logs repeat the same few styles across thousands of separate runs.
    fn set_graphics_rendition(&mut self, params: &mut ParamsIter<'_>) {
        let mut styles = *self.cursor.pending_styles;
        styles.add_style_from_ansi_params(params);
        // Skip complex backgrounds that would evict a simple log style on each color change.
        if !matches!(styles.background, None | Some(AnsiCode::Reset)) {
            self.cursor.pending_styles.set(styles);
            return;
        }
        let index = match styles.foreground {
            Some(AnsiCode::NamedColor(color)) => color as usize,
            Some(AnsiCode::ColorIndex(index)) => index as usize,
            Some(AnsiCode::RgbCode((r, g, b))) => (r ^ g ^ b) as usize,
            _ => {
                self.cursor.pending_styles.set(styles);
                return;
            },
        };
        let saved = &mut self.recent_styles[index % self.recent_styles.len()];
        if **saved != styles || saved.styled_underlines_enabled != styles.styled_underlines_enabled
        {
            saved.set(styles);
        }
        self.cursor.pending_styles = saved.clone();
    }

    pub(super) fn dispatch_csi(
        &mut self,
        params: &Params,
        intermediates: &[u8],
        ignore: bool,
        c: char,
    ) {
        let mut params_iter = params.iter();
        // Printing retains the position past the last cell for combining
        // marks. Editing acts on the visible cell and cancels a pending wrap.
        if matches!(c, 'X' | 'P' | '@') {
            self.cursor.x = self.cursor_column();
        }
        match c {
            'm' => {
                if intermediates.is_empty() {
                    self.set_graphics_rendition(&mut params_iter);
                } else if intermediates == b"=" {
                    self.mark_button(&mut params_iter);
                }
            },
            'C' | 'a' => {
                // move cursor forward
                let move_by = next_param_or(&mut params_iter, 1);
                self.move_cursor_forward_until_edge(move_by);
            },
            'K' => {
                self.csi_erase_in_line(params);
            },
            'J' => {
                self.csi_erase_in_display(params);
            },
            'H' | 'f' if params.len() == 1 && params.iter().eq([&[0][..]]) => {
                self.move_cursor_home()
            },
            'H' | 'f' => {
                // goto row/col
                // we subtract 1 from the row/column because these are 1 indexed
                let row = next_param_or(&mut params_iter, 1).saturating_sub(1);
                let col = next_param_or(&mut params_iter, 1).saturating_sub(1);
                self.move_cursor_to(col, row, EMPTY_TERMINAL_CHARACTER);
            },
            'A' => {
                // move cursor up until edge of screen
                let move_up_count = next_param_or(&mut params_iter, 1);
                self.move_cursor_up(move_up_count);
            },
            'B' | 'e' => {
                // move cursor down until edge of screen
                let move_down_count = next_param_or(&mut params_iter, 1);
                let pad_character = EMPTY_TERMINAL_CHARACTER;
                self.move_cursor_down_until_edge_of_screen(move_down_count, pad_character);
            },
            'D' => {
                let move_back_count = next_param_or(&mut params_iter, 1);
                self.move_cursor_back(move_back_count);
            },
            'l' => {
                self.csi_reset_modes(params, intermediates);
            },
            'h' => {
                self.csi_set_modes(params, intermediates);
            },
            'p' if !ignore && intermediates == b"?$" => {
                for param in params {
                    let &[mode] = param else { continue };
                    let value = self.private_mode_status(mode);
                    let response = format!("\x1b[?{mode};{value}$y");
                    self.pending_messages_to_pty.push(response.into_bytes());
                }
            },
            'r' if !ignore && intermediates.is_empty() => {
                if params.len() > 1 {
                    let top = next_param_or(&mut params_iter, 1).saturating_sub(1);
                    let bottom = params_iter
                        .next()
                        .map(|param| param[0] as usize)
                        .filter(|&param| param != 0)
                        .map(|bottom| {
                            std::cmp::min(self.height.saturating_sub(1), bottom.saturating_sub(1))
                        });
                    self.set_scroll_region(top, bottom);
                } else {
                    self.set_scroll_region_to_viewport_size();
                }
            },
            'M' => {
                // delete lines if currently inside scroll region, or otherwise
                // delete lines in the entire viewport
                let line_count_to_delete = next_param_or(&mut params_iter, 1);
                let mut pad_character = EMPTY_TERMINAL_CHARACTER;
                pad_character.styles = self.cursor.pending_styles.clone();
                self.delete_lines_in_scroll_region(line_count_to_delete, pad_character);
            },
            'L' => {
                // insert blank lines if inside scroll region, or otherwise insert
                // blank lines in the entire viewport
                let line_count_to_add = next_param_or(&mut params_iter, 1);
                let mut pad_character = EMPTY_TERMINAL_CHARACTER;
                pad_character.styles = self.cursor.pending_styles.clone();
                self.add_empty_lines_in_scroll_region(line_count_to_add, pad_character);
            },
            'G' | '`' => {
                let column = next_param_or(&mut params_iter, 1).saturating_sub(1);
                let column = std::cmp::min(column, self.width.saturating_sub(1));
                self.move_cursor_to_column(column);
            },
            'g' => {
                let clear_type = next_param_or(&mut params_iter, 0);
                if clear_type == 0 {
                    self.clear_tabstop(self.cursor_column());
                } else if clear_type == 3 {
                    self.clear_all_tabstops();
                }
            },
            'd' => {
                // goto line
                let line = next_param_or(&mut params_iter, 1).saturating_sub(1);
                let pad_character = EMPTY_TERMINAL_CHARACTER;
                self.move_cursor_to_line(line, pad_character);
            },
            'P' => {
                // erase characters
                let count = next_param_or(&mut params_iter, 1);
                self.erase_characters(count, self.cursor.pending_styles.clone());
            },
            'X' => {
                // erase characters and replace with empty characters of current style
                let count = next_param_or(&mut params_iter, 1);
                self.replace_with_empty_chars(count, self.cursor.pending_styles.clone());
            },
            'T' => {
                /*
                 * 124  54  T   SD
                 * Scroll down, new lines inserted at top of screen
                 * [4T = Scroll down 4, bring previous lines back into view
                 */
                let line_count = next_param_or(&mut params_iter, 1);
                self.rotate_scroll_region_up(line_count);
            },
            'S' => {
                self.csi_scroll_up_or_graphics_query(params, intermediates);
            },
            's' if !ignore && intermediates.is_empty() => {
                self.save_cursor_position();
            },
            'u' if intermediates == b">" || intermediates == b"=" => {
                self.csi_kitty_keyboard_set(params);
            },
            'u' if intermediates == b"<" => {
                self.csi_kitty_keyboard_pop();
            },
            'u' if intermediates == b"?" => {
                self.csi_kitty_keyboard_query();
            },
            'u' => {
                self.restore_cursor_position();
            },
            '@' => {
                let count = next_param_or(&mut params_iter, 1);
                for _ in 0..self.columns_to_change(count) {
                    let mut pad_character = EMPTY_TERMINAL_CHARACTER;
                    pad_character.styles = self.cursor.pending_styles.clone();
                    self.add_character_at_cursor_position(pad_character, true);
                }
            },
            'b' => {
                if let Some(c) = self.preceding_char.clone() {
                    self.repeated_character = true;
                    // A screen full of the character is the most that anyone could see of it.
                    let count = next_param_or(&mut params_iter, 1).min(self.width * self.height);
                    for _ in 0..count {
                        self.add_character(c.clone());
                    }
                }
            },
            'E' => {
                // Moves cursor to beginning of the line n (default 1) lines down.
                let count = next_param_or(&mut params_iter, 1);
                let pad_character = EMPTY_TERMINAL_CHARACTER;
                self.move_cursor_to_beginning_of_line();
                self.move_cursor_down_until_edge_of_screen(count, pad_character);
            },
            'F' => {
                // Moves cursor to beginning of the line n (default 1) lines up.
                let count = next_param_or(&mut params_iter, 1);
                self.move_cursor_to_beginning_of_line();
                self.move_cursor_up(count);
            },
            'I' => {
                // Each stop is at least one column further.
                for _ in 0..next_param_or(&mut params_iter, 1).min(self.width) {
                    self.advance_to_next_tabstop();
                }
            },
            'q' => {
                self.csi_cursor_style_or_version(params, intermediates);
            },
            'Z' => {
                for _ in 0..next_param_or(&mut params_iter, 1).min(self.width) {
                    self.move_to_previous_tabstop();
                }
            },
            'c' => {
                self.csi_device_attributes(intermediates);
            },
            'n' => {
                self.csi_device_status_report(params, intermediates);
            },
            'x' => {
                // DECREQTPARM - Request Terminal Parameters
                // https://vt100.net/docs/vt100-ug/chapter3.html#DECREQTPARM
                //
                // Respond with (same as xterm): Parity NONE, 8 bits,
                // xmitspeed 38400, recvspeed 38400.  (CLoCk MULtiplier =
                // 1, STP option flags = 0)
                //
                // (xterm used to respond to DECREQTPARM in all modes.
                // Now it seems to only do so when explicitly in VT100 mode.)
                let query = next_param_or(&mut params_iter, 0);
                match query {
                    0 | 1 => {
                        let response = format!("\u{1b}[{};1;1;128;128;1;0x", query + 2);
                        self.pending_messages_to_pty
                            .push(response.as_bytes().to_vec());
                    },
                    _ => {},
                }
            },
            't' => {
                self.csi_window_ops(params);
            },
            _ => {
                if self.debug {
                    log::warn!("Unhandled csi: {}->{:?}", c, params);
                }
            },
        }
    }

    /// EL: clear the cursor's line (0 => right of the cursor, 1 => left of it, 2 => all).
    fn csi_erase_in_line(&mut self, params: &Params) {
        let mut params_iter = params.iter();
        if let Some(clear_type) = params_iter.next().map(|param| param[0]) {
            // A full row has no trailing cells to fill. Bar renderers finish
            // even full-width lines with EL, using the current background.
            if clear_type == 0 && !self.disable_linewrap && self.cursor.x == self.width {
                return;
            }
            if clear_type <= 2 {
                self.cursor.x = self.cursor_column();
            }
            let mut char_to_replace = EMPTY_TERMINAL_CHARACTER;
            if let Some(background_color) = self.cursor.pending_styles.background {
                char_to_replace
                    .styles
                    .update(|styles| styles.background = Some(background_color));
            }
            if clear_type == 0 {
                self.replace_characters_in_line_after_cursor(char_to_replace);
                if self.cursor.x == 0 {
                    self.prompt_row_erased();
                    self.row_erased_from_start();
                }
            } else if clear_type == 1 {
                self.replace_characters_in_line_before_cursor(char_to_replace);
            } else if clear_type == 2 {
                self.clear_cursor_line();
                self.row_erased_from_start();
            }
        };
    }

    /// ED: clear the screen (0 => below the cursor, 1 => above it, 2 => all, 3 => the scrollback).
    fn csi_erase_in_display(&mut self, params: &Params) {
        let mut params_iter = params.iter();
        let mut char_to_replace = EMPTY_TERMINAL_CHARACTER;
        if let Some(background_color) = self.cursor.pending_styles.background {
            char_to_replace
                .styles
                .update(|styles| styles.background = Some(background_color));
        }
        if let Some(clear_type) = params_iter.next().map(|param| param[0]) {
            if clear_type <= 2 {
                self.cursor.x = self.cursor_column();
            }
            if clear_type == 0 {
                if (self.cursor.x, self.cursor.y) == (0, 0) {
                    self.note_screen_replaced();
                }
                self.clear_all_after_cursor(char_to_replace);
                if self.cursor.x == 0 {
                    self.row_erased_from_start();
                }
            } else if clear_type == 1 {
                self.clear_all_before_cursor(char_to_replace);
            } else if clear_type == 2 {
                self.note_screen_replaced();
                self.set_scroll_region_to_viewport_size();
                self.fill_viewport(char_to_replace);
                self.note_screen_begins();
                if let Some(images_to_reap) = self.sixel_grid.clear() {
                    self.sixel_grid.reap_images(images_to_reap);
                }
                self.kitty
                    .grid
                    .clear_visible_placements(self.lines_above.len());
            } else if clear_type == 3 {
                let dropped_rows = self.lines_above.len();
                self.clear_lines_above();
                if let Some(images_to_reap) = self.sixel_grid.clear() {
                    self.sixel_grid.reap_images(images_to_reap);
                }
                // Only the images that lived in the scrollback go with it - the ones on screen
                // are untouched, per "the other commands to erase text must have no effect on
                // graphics".
                self.kitty.grid.drop_scrollback_rows(dropped_rows);
                self.kitty_invalidate_anchors();
            }
        };
    }

    /// RM and DECRST: reset ANSI modes, or DEC private modes after `?`.
    fn csi_reset_modes(&mut self, params: &Params, intermediates: &[u8]) {
        let params_iter = params.iter();
        let first_intermediate_is_questionmark = matches!(intermediates.first(), Some(b'?'));
        if first_intermediate_is_questionmark {
            for param in params_iter.map(|param| param[0]) {
                match param {
                    2026 => {
                        self.unlock_renders();
                    },
                    2004 => {
                        self.bracketed_paste_mode = false;
                    },
                    1049 => {
                        if let Some(mut alternate_screen_state) = self.alternate_screen_state.take()
                        {
                            self.note_screen_replaced();
                            self.kitty.grid.teardown();
                            alternate_screen_state.apply_contents_to(
                                &mut self.lines_above,
                                &mut self.viewport,
                                &mut self.cursor,
                                &mut self.sixel_grid,
                                &mut self.kitty.grid,
                                &mut self.supports_kitty_keyboard_protocol,
                            );
                            self.horizontal_tabstops = alternate_screen_state.horizontal_tabstops;
                        }
                        self.alternate_screen_state = None;
                        self.invalidate_scroll_offset();
                        self.enter_row(RowEntry::Settled);
                        self.clear_viewport_before_rendering = true;
                        // The alternative viewport might have been of a different size, and the
                        // margins of the program that left would confine the shell.
                        self.force_change_size(self.height, self.width);
                        self.set_scroll_region_to_viewport_size();
                        self.mark_for_rerender();
                    },
                    25 => {
                        self.hide_cursor();
                        self.mark_for_rerender();
                    },
                    1 => {
                        self.cursor_key_mode = false;
                        self.keypad_mode_left();
                    },
                    3 => {
                        // DECCOLM - only side effects
                        self.set_scroll_region_to_viewport_size();
                        self.clear_all(EMPTY_TERMINAL_CHARACTER);
                        self.cursor.x = 0;
                        self.cursor.y = 0;
                    },
                    6 => self.set_origin_mode(false),
                    7 => {
                        self.disable_linewrap = true;
                    },
                    80 => {
                        self.sixel_scrolling = false;
                    },
                    1000 => {
                        self.mouse_tracking = MouseTracking::Off;
                    },
                    1002 => {
                        self.mouse_tracking = MouseTracking::Off;
                    },
                    1003 => {
                        self.mouse_tracking = MouseTracking::Off;
                    },
                    1004 => {
                        self.focus_event_tracking = false;
                    },
                    1005 => {
                        self.mouse_mode = MouseMode::NoEncoding;
                    },
                    1006 => {
                        self.mouse_mode = MouseMode::NoEncoding;
                    },
                    // Only recorded: the program still gets cell reports, and DECRQM still says
                    // that the mode is unknown.
                    1016 => {
                        self.pixel_mouse_requested = false;
                    },
                    2031 => {
                        self.color_palette_notification_enabled = false;
                    },
                    2033 => {
                        self.visibility_reports.enabled = false;
                    },
                    2048 => {
                        self.in_band_resize.reset();
                    },
                    _ => {},
                };
            }
        } else {
            for param in params_iter.map(|param| param[0]) {
                match param {
                    4 => {
                        self.insert_mode = false;
                    },
                    20 => {
                        self.new_line_mode = false;
                    },
                    _ => {},
                }
            }
        }
    }

    /// SM and DECSET: set ANSI modes, or DEC private modes after `?`.
    fn csi_set_modes(&mut self, params: &Params, intermediates: &[u8]) {
        let params_iter = params.iter();
        let first_intermediate_is_questionmark = matches!(intermediates.first(), Some(b'?'));
        if first_intermediate_is_questionmark {
            for param in params_iter.map(|param| param[0]) {
                match param {
                    25 => {
                        self.show_cursor();
                        self.mark_for_rerender();
                    },
                    2026 => {
                        self.lock_renders();
                    },
                    2004 => {
                        self.bracketed_paste_mode = true;
                    },
                    1049 => {
                        // enter alternate buffer
                        if self.alternate_screen_state.is_some() {
                            continue;
                        }
                        self.note_screen_replaced();
                        let current_lines_above = self.lines_above.take();
                        let current_viewport = std::mem::replace(
                            &mut self.viewport,
                            VecDeque::from(vec![Row::new().canonical()]),
                        );
                        let current_cursor = std::mem::replace(
                            &mut self.cursor,
                            Cursor::new(0, 0, self.styled_underlines),
                        );
                        let current_supports_kitty_keyboard_protocol =
                            std::mem::replace(&mut self.supports_kitty_keyboard_protocol, false);
                        let (new_sixel_grid, new_kitty_grid) = self.new_image_grids();
                        let alternate_sixelgrid =
                            std::mem::replace(&mut self.sixel_grid, new_sixel_grid);
                        let alternate_kittygrid =
                            std::mem::replace(&mut self.kitty.grid, new_kitty_grid);
                        alternate_kittygrid.hide_images();
                        self.invalidate_scroll_offset();
                        self.enter_row(RowEntry::Settled);
                        self.alternate_screen_state = Some(AlternateScreenState::new(
                            current_lines_above,
                            current_viewport,
                            current_cursor,
                            std::mem::replace(
                                &mut self.horizontal_tabstops,
                                super::TabStops::new(self.width),
                            ),
                            alternate_sixelgrid,
                            alternate_kittygrid,
                            current_supports_kitty_keyboard_protocol,
                        ));
                        self.clear_viewport_before_rendering = true;
                        self.scrollback_buffer_lines = self.recalculate_scrollback_buffer_count();
                        self.output_buffer.update_all_lines(); // make sure the screen gets cleared in the next render
                    },
                    1 => {
                        self.cursor_key_mode = true;
                    },
                    3 => {
                        // DECCOLM - only side effects
                        self.set_scroll_region_to_viewport_size();
                        self.clear_all(EMPTY_TERMINAL_CHARACTER);
                        self.cursor.x = 0;
                        self.cursor.y = 0;
                    },
                    6 => self.set_origin_mode(true),
                    7 => {
                        self.disable_linewrap = false;
                    },
                    80 => {
                        self.sixel_scrolling = true;
                    },
                    1000 => {
                        self.mouse_tracking = MouseTracking::Normal;
                    },
                    1002 => {
                        self.mouse_tracking = MouseTracking::ButtonEventTracking;
                    },
                    1003 => {
                        self.mouse_tracking = MouseTracking::AnyEventTracking;
                    },
                    1004 => {
                        self.focus_event_tracking = true;
                    },
                    1005 => {
                        self.mouse_mode = MouseMode::Utf8;
                    },
                    1006 => {
                        self.mouse_mode = MouseMode::Sgr;
                    },
                    1016 => {
                        self.pixel_mouse_requested = true;
                    },
                    2031 => {
                        self.color_palette_notification_enabled = true;
                    },
                    2033 => {
                        self.visibility_reports.enabled = true;
                    },
                    2048 => {
                        self.in_band_resize.enable();
                    },
                    _ => {},
                }
            }
        } else {
            for param in params_iter.map(|param| param[0]) {
                match param {
                    4 => {
                        self.insert_mode = true;
                    },
                    20 => {
                        self.new_line_mode = true;
                    },
                    _ => {},
                }
            }
        }
    }

    /// DECRQM: 0 for unrecognised modes, 1 for set and 2 for reset.
    fn private_mode_status(&self, mode: u16) -> u8 {
        let set = match mode {
            1 => self.cursor_key_mode,
            6 => self.origin_mode,
            7 => !self.disable_linewrap,
            25 => !self.cursor_is_hidden,
            80 => self.sixel_scrolling,
            1000 => self.mouse_tracking == MouseTracking::Normal,
            1002 => self.mouse_tracking == MouseTracking::ButtonEventTracking,
            1003 => self.mouse_tracking == MouseTracking::AnyEventTracking,
            1004 => self.focus_event_tracking,
            1005 => matches!(self.mouse_mode, MouseMode::Utf8),
            1006 => matches!(self.mouse_mode, MouseMode::Sgr),
            1049 => self.alternate_screen_state.is_some(),
            2004 => self.bracketed_paste_mode,
            2026 => return 2, // Yinz synchronises its own frames.
            2031 => self.color_palette_notification_enabled,
            2033 => self.visibility_reports.enabled,
            2048 => self.in_band_resize.is_enabled(),
            _ => return 0,
        };
        if set {
            1
        } else {
            2
        }
    }

    /// SU: scroll up; after `?`, XTSMGRAPHICS graphics queries.
    fn csi_scroll_up_or_graphics_query(&mut self, params: &Params, intermediates: &[u8]) {
        let mut params_iter = params.iter();
        let first_intermediate_is_questionmark = matches!(intermediates.first(), Some(b'?'));
        if first_intermediate_is_questionmark {
            let query_type = params_iter.next();
            let is_query = matches!(params_iter.next(), Some(&[1]));
            if is_query {
                // XTSMGRAPHICS
                match query_type {
                    Some(&[1]) => {
                        // number of color registers
                        let response = if self.sixel_host_support {
                            "\u{1b}[?1;0;65536S"
                        } else {
                            "\u{1b}[?1;3;0S"
                        };
                        self.pending_messages_to_pty
                            .push(response.as_bytes().to_vec());
                    },
                    Some(&[2]) => {
                        // Sixel graphics geometry in pixels
                        if !self.sixel_host_support {
                            let response = "\u{1b}[?2;3;0S";
                            self.pending_messages_to_pty
                                .push(response.as_bytes().to_vec());
                        } else {
                            if let Some(character_cell_size) = *self.character_cell_size.borrow() {
                                let sixel_area_geometry = format!(
                                    "\u{1b}[?2;0;{};{}S",
                                    character_cell_size.width * self.width,
                                    character_cell_size.height * self.height,
                                );
                                self.pending_messages_to_pty
                                    .push(sixel_area_geometry.as_bytes().to_vec());
                            }
                        }
                    },
                    _ => {
                        // unsupported (eg. ReGIS graphics geometry)
                    },
                }
            }
        } else {
            // move scroll up
            let count = next_param_or(&mut params_iter, 1);
            self.rotate_scroll_region_down(count);
        }
    }

    /// Both push and set select the single supported layer. Omitted flags
    /// behave like zero, even if a previous negotiation enabled the protocol.
    fn csi_kitty_keyboard_set(&mut self, params: &Params) {
        if !self.explicitly_disable_kitty_keyboard_protocol {
            self.supports_kitty_keyboard_protocol = next_param_or(&mut params.iter(), 0) > 0;
        }
    }

    /// `CSI < u`: pop kitty keyboard flags.
    fn csi_kitty_keyboard_pop(&mut self) {
        // Yinz only supports the first "progressive enhancement" layer of the kitty keyboard
        // protocol
        if !self.explicitly_disable_kitty_keyboard_protocol {
            self.supports_kitty_keyboard_protocol = false;
        }
    }

    /// `CSI ? u`: report the kitty keyboard flags in effect.
    fn csi_kitty_keyboard_query(&mut self) {
        // Yinz only supports the first "progressive enhancement" layer of the kitty keyboard
        // protocol
        let reply = if self.supports_kitty_keyboard_protocol {
            "\u{1b}[?1u"
        } else {
            "\u{1b}[?0u"
        };
        self.pending_messages_to_pty.push(reply.as_bytes().to_vec());
    }

    /// DECSCUSR (`CSI Ps SP q`) sets the cursor style; XTVERSION (`CSI > q`) reports Yinz's version.
    fn csi_cursor_style_or_version(&mut self, params: &Params, intermediates: &[u8]) {
        let mut params_iter = params.iter();
        let first_intermediate_is_space = matches!(intermediates.first(), Some(b' '));
        if first_intermediate_is_space {
            // DECSCUSR (CSI Ps SP q) -- Set Cursor Style.
            let cursor_style_id = next_param_or(&mut params_iter, 0);
            let shape = match cursor_style_id {
                0 => Some(CursorShape::Initial),
                2 => Some(CursorShape::Block),
                1 => Some(CursorShape::BlinkingBlock),
                3 => Some(CursorShape::BlinkingUnderline),
                4 => Some(CursorShape::Underline),
                5 => Some(CursorShape::BlinkingBeam),
                6 => Some(CursorShape::Beam),
                _ => None,
            };
            if let Some(cursor_shape) = shape {
                self.cursor.change_shape(cursor_shape);
            }
        } else if matches!(intermediates.first(), Some(b'>')) {
            let version = version_number(VERSION);
            let xtversion = format!("\u{1b}P>|Yinz({})\u{1b}\\", version);
            self.pending_messages_to_pty
                .push(xtversion.as_bytes().to_vec());
        }
    }

    /// DA1 and DA2: identify the terminal.
    fn csi_device_attributes(&mut self, intermediates: &[u8]) {
        // identify terminal
        // https://vt100.net/docs/vt510-rm/DA1.html
        match intermediates.first() {
            None | Some(0) => {
                // primary device attributes - VT220 with OSC 52 clipboard, advertising
                // sixel (attribute 4) only if the attached terminal supports it
                let terminal_capabilities = if self.sixel_host_support {
                    "\u{1b}[?62;4;52c"
                } else {
                    "\u{1b}[?62;52c"
                };
                self.pending_messages_to_pty
                    .push(terminal_capabilities.as_bytes().to_vec());
            },
            Some(b'>') => {
                // secondary device attributes
                let version = version_number(VERSION);
                let text = format!("\u{1b}[>0;{};1c", version);
                self.pending_messages_to_pty.push(text.as_bytes().to_vec());
            },
            _ => {},
        }
    }

    /// DSR: device status and cursor position reports; after `?`, palette-mode queries.
    fn csi_device_status_report(&mut self, params: &Params, intermediates: &[u8]) {
        let mut params_iter = params.iter();
        // DSR - device status report
        // https://vt100.net/docs/vt510-rm/DSR.html
        let first_intermediate_is_questionmark = matches!(intermediates.first(), Some(b'?'));
        if first_intermediate_is_questionmark {
            // CSI ? 996 n — query host terminal color-palette mode
            // (Contour spec; see contour-terminal.org). Yinz
            // short-circuits this query: we know the host's mode
            // from our own startup `\e[?996n` plus unsolicited DSR
            // 997 updates while `\e[?2031h` is enabled, so the
            // pane gets answered locally without a host round-trip.
            // Pushing onto `pending_forwarded_queries` enrols the
            // query in the existing Grid → Tab → Screen pipeline;
            // Screen recognises the variant and writes the reply
            // straight to the pane's pty.
            for param in params_iter.map(|param| param[0]) {
                match param {
                    996 => self
                        .pending_forwarded_queries
                        .push(crate::host_query::HostQuery::ColorPaletteMode),
                    // Whether anyone can see the pane, which the screen knows.
                    998 => self
                        .pending_forwarded_queries
                        .push(crate::host_query::HostQuery::PaneVisibility),
                    _ => {},
                }
            }
        } else {
            match next_param_or(&mut params_iter, 0) {
                5 => {
                    // report terminal status
                    let all_good = "\u{1b}[0n";
                    self.pending_messages_to_pty
                        .push(all_good.as_bytes().to_vec());
                },
                6 => {
                    // CPR - cursor position report

                    let offset = if self.origin_mode {
                        self.scroll_region.0
                    } else {
                        0
                    };
                    let position_report = format!(
                        "\u{1b}[{};{}R",
                        self.cursor.y.saturating_sub(offset) + 1,
                        self.cursor_column() + 1
                    );
                    self.pending_messages_to_pty
                        .push(position_report.as_bytes().to_vec());
                },
                _ => {},
            }
        }
    }

    /// XTWINOPS: window size reports and the title stack.
    fn csi_window_ops(&mut self, params: &Params) {
        let mut params_iter = params.iter();
        match next_param_or(&mut params_iter, 1) {
            14 => {
                // Forward to host: apps asking for text-area pixels
                // want the real window size, not Yinz's synthesised
                // (cell_size * grid_size) value. The host's reply will
                // be written back to this pane by the forwarding
                // infrastructure on Screen.
                self.pending_forwarded_queries
                    .push(crate::host_query::HostQuery::TextAreaPixelSize);
            },
            16 => {
                // Forward to host: character-cell pixel size.
                self.pending_forwarded_queries
                    .push(crate::host_query::HostQuery::CharacterCellPixelSize);
            },
            18 => {
                // report text area
                let text_area_report = format!("\x1b[8;{};{}t", self.height, self.width);
                self.pending_messages_to_pty
                    .push(text_area_report.as_bytes().to_vec());
            },
            22 => {
                self.push_current_title_to_stack();
            },
            23 => {
                self.pop_title_from_stack();
            },
            _ => {},
        }
    }
}
