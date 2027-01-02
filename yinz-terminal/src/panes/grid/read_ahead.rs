//! Reading a pane's text together with output that its grid has not parsed yet.

use std::cell::RefCell;
use std::rc::Rc;

use super::kitty::KittyState;
use super::{theme_input, AlternateScreenState, Grid};
use crate::panes::kitty_graphics::{KittyApcInterceptor, Piece};
use crate::panes::link_handler::LinkHandler;
use crate::panes::parser_boundary::ParserBoundary;

/// Everything a pane's program has printed and that is still kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FullDump {
    pub text: String,
    /// The line of `text` to look at first, counted from 1: the one in the cursor's row. In a pane
    /// that is scrolled up, that row shows a line from further up.
    pub line: usize,
}

impl Grid {
    /// All text of this grid, with ANSI styles if `ansi`.
    pub fn full_dump(&self, ansi: bool) -> FullDump {
        let text = if ansi {
            self.dump_screen_with_ansi(true)
        } else {
            self.dump_screen(true)
        };
        FullDump {
            text,
            line: self.cursor_line_in_dump(),
        }
    }

    /// What [`Grid::full_dump`] will return once this grid is scrolled to the bottom and has
    /// parsed `output`, going on from the state of `parser` and `interceptor`. This grid stays as
    /// it is, and nothing that `output` asks for happens.
    pub fn full_dump_after<'a>(
        &self,
        mut parser: vte::Parser,
        mut interceptor: KittyApcInterceptor,
        mut boundary: ParserBoundary,
        output: impl IntoIterator<Item = &'a [u8]>,
        ansi: bool,
    ) -> FullDump {
        let mut ahead = self.read_ahead();
        ahead.reset_viewport();
        // End markers depend on the active launch. Never share mutable
        // palettes or consume updates from the live grid while reading ahead.
        ahead.agent_theme.launch = self.agent_theme.launch.clone();
        let mut partial = Vec::new();
        'reads: for bytes in output {
            let mut joined;
            let mut rest = if partial.is_empty() {
                bytes
            } else if theme_input::extend_reply(&mut partial, bytes) {
                continue;
            } else {
                joined = std::mem::take(&mut partial);
                joined.extend_from_slice(bytes);
                &joined
            };
            while let Some(marker) = theme_input::next_marker(rest) {
                ahead.read_application_bytes(
                    &mut parser,
                    &mut interceptor,
                    &mut boundary,
                    marker.before,
                );
                if marker.frame.is_empty() {
                    partial.extend_from_slice(marker.after);
                    continue 'reads;
                }
                marker.apply(&mut ahead, &mut parser, &mut interceptor, &mut boundary);
                rest = marker.after;
            }
            ahead.read_application_bytes(&mut parser, &mut interceptor, &mut boundary, rest);
        }
        let mut dump = ahead.full_dump(ansi);
        // Each screen has lines of its own.
        let same_lines = !self.is_alternate_mode_active() && !ahead.is_alternate_mode_active();
        if self.is_scrolled && same_lines {
            // The lines above the one that is shown can be fewer by now.
            let gone = ahead.lines_above.lines_gone() - self.lines_above.lines_gone();
            let shown = self.cursor_line_in_dump().saturating_sub(gone);
            dump.line = shown.clamp(1, ahead.lines_in_dump());
        }
        dump
    }

    fn read_application_bytes(
        &mut self,
        parser: &mut vte::Parser,
        interceptor: &mut KittyApcInterceptor,
        boundary: &mut ParserBoundary,
        bytes: &[u8],
    ) {
        let (bytes, _) = self.prepare_application_input(parser, interceptor, boundary, bytes);
        // A query stops a pane until its answer comes, but the answer goes
        // to the program and changes nothing here.
        let mut pieces = interceptor.split(&bytes);
        while let Some(piece) = pieces.next() {
            match piece {
                Piece::Run(run) => {
                    parser.advance(self, run);
                    boundary.advance(run);
                },
                Piece::Forward(bytes) => {
                    parser.advance(self, bytes.as_slice());
                    boundary.advance(bytes.as_slice());
                },
                Piece::CaptureStarted => {
                    if parser.is_discarding_osc() {
                        pieces.reset_interceptor();
                        parser.advance(self, b"\x1b_G");
                        boundary.advance(b"\x1b_G");
                    }
                },
                Piece::Captured(command) => {
                    boundary.finish_kitty_command();
                    self.handle_kitty_apc(&command);
                },
                Piece::Abandoned(bytes) => {
                    self.abandon_kitty_apc();
                    parser.advance(self, bytes.as_slice());
                    boundary.advance(bytes.as_slice());
                },
                Piece::Oversized(control) => {
                    boundary.finish_kitty_command();
                    self.reject_oversized_kitty_apc(&control);
                },
            }
        }
    }

    /// A copy to parse output with that this grid is yet to parse as well. It has all that decides
    /// how the output changes the text, and nothing that would let the output be noticed outside:
    /// its links and images are its own, its images are blank, and answers to the program and
    /// everything else it reports are dropped with it. It cannot be drawn.
    ///
    /// The rows are cloned, because serializing them as a migration does takes far longer.
    fn read_ahead(&self) -> Grid {
        let cell = Rc::new(RefCell::new(*self.character_cell_size.borrow()));
        let kitty_images = Rc::new(RefCell::new(Default::default()));
        let mut ahead = Grid::new(
            self.height,
            self.width,
            self.terminal_emulator_colors.clone(),
            self.terminal_emulator_color_codes.clone(),
            Rc::new(RefCell::new(LinkHandler::new())),
            cell.clone(),
            Default::default(),
            kitty_images.clone(),
            self.style,
            // The pane logs what it does not know when it parses the output.
            false,
            self.arrow_fonts,
            self.styled_underlines,
            self.osc8_hyperlinks,
            self.explicitly_disable_kitty_keyboard_protocol,
        );

        ahead.lines_above = self.lines_above.clone();
        ahead.viewport = self.viewport.clone();
        ahead.lines_below = self.lines_below.clone();
        ahead.is_scrolled = self.is_scrolled;
        ahead.scrollback_buffer_lines = self.scrollback_buffer_lines;
        ahead.sixel_grid = self.sixel_grid.read_ahead(cell.clone());
        ahead.kitty = KittyState {
            grid: self
                .kitty
                .grid
                .read_ahead(cell.clone(), kitty_images.clone()),
            parser: self.kitty.parser.read_ahead(),
            host_support: self.kitty.host_support,
        };
        ahead.sixel_host_support = self.sixel_host_support;
        ahead.alternate_screen_state =
            self.alternate_screen_state
                .as_ref()
                .map(|primary| AlternateScreenState {
                    lines_above: primary.lines_above.clone(),
                    viewport: primary.viewport.clone(),
                    cursor: primary.cursor.clone(),
                    horizontal_tabstops: primary.horizontal_tabstops.clone(),
                    sixel_grid: primary.sixel_grid.read_ahead(cell.clone()),
                    kitty_grid: primary.kitty_grid.read_ahead(cell, kitty_images),
                    supports_kitty_keyboard_protocol: primary.supports_kitty_keyboard_protocol,
                });

        ahead.cursor = self.cursor.clone();
        ahead.saved_cursor_position = self.saved_cursor_position.clone();
        ahead.horizontal_tabstops = self.horizontal_tabstops.clone();
        ahead.scroll_region = self.scroll_region;
        ahead.active_charset = self.active_charset;
        ahead.preceding_char = self.preceding_char.clone();
        ahead.origin_mode = self.origin_mode;
        ahead.sixel_scrolling = self.sixel_scrolling;
        ahead.insert_mode = self.insert_mode;
        ahead.disable_linewrap = self.disable_linewrap;
        ahead.new_line_mode = self.new_line_mode;

        // Whether text goes on in the next row or replaces what is there.
        ahead.row_entry = self.row_entry;
        ahead.returned_from_edge_of = self.returned_from_edge_of;
        ahead.is_filling_reversed_row = self.is_filling_reversed_row;
        ahead.prompt_row = self.prompt_row;

        // The start of a device control string.
        ahead.ui_component_bytes = self.ui_component_bytes.clone();
        ahead.nested_frame_bytes = self.nested_frame_bytes.clone();
        ahead.xtgettcap_bytes = self.xtgettcap_bytes.clone();
        ahead
    }
}
