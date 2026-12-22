use crate::output::CharacterChunk;
use crate::pane::GuestChoiceIndicator;
use crate::panes::{
    AnsiCode, CharacterStyles, RcCharacterStyles, TerminalCharacter, EMPTY_TERMINAL_CHARACTER,
};
use crate::ui::boundaries::boundary_type;
use crate::ui::hint_text::{
    exit_code_segments, hover_segments, rerun_segments, resize_segments, suspended_marker_segments,
    suspended_segments, HintExitStatus, HintLevel, HintSegment, HintTier,
};
use crate::ClientId;
use yinz_runtime::errors::prelude::*;
use yinz_types::animation::blend;
use yinz_types::data::PaletteColor;
use yinz_types::multiplayer::ColorSlot;
use yinz_types::pane_size::{Offset, PaneGeom, Viewport};
use yinz_types::position::Position;
use yinz_types::structured_render::{ButtonCell, CellDensity};
use yinz_types::style::Style;

use std::iter::repeat_n;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

fn styled_characters(
    characters: &str,
    style_character: impl Fn(&mut CharacterStyles),
) -> Vec<TerminalCharacter> {
    characters
        .chars()
        .map(|character| {
            let mut styles = RcCharacterStyles::reset();
            styles.update(|styles| style_character(styles));
            TerminalCharacter::new_styled(character, styles)
        })
        .collect()
}

/// Indexed colors follow the same approximation as frame blending; host ANSI slots
/// cannot be measured exactly without the host's palette.
fn palette_luminance(color: PaletteColor) -> f64 {
    let (r, g, b) = match color {
        PaletteColor::Rgb(rgb) => rgb,
        PaletteColor::EightBit(index) => yinz_types::colors::eightbit_to_rgb(index),
    };
    let linear = |channel: u8| {
        let value = f64::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn ribbon_foreground(
    foreground: PaletteColor,
    base: PaletteColor,
    background: PaletteColor,
) -> PaletteColor {
    for candidate in [foreground, base] {
        if contrast_ratio(candidate, background) >= MIN_RIBBON_CONTRAST {
            return candidate;
        }
    }
    readable_extreme(background)
}

const MIN_RIBBON_CONTRAST: f64 = 4.5;

/// WCAG contrast ratio between two colors, using `palette_luminance`.
fn contrast_ratio(first: PaletteColor, second: PaletteColor) -> f64 {
    let (first, second) = (palette_luminance(first), palette_luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

/// Black or white, whichever contrasts more with `background`. The better one always reaches
/// at least 4.58:1.
fn readable_extreme(background: PaletteColor) -> PaletteColor {
    if contrast_ratio(BLACK, background) >= contrast_ratio(WHITE, background) {
        BLACK
    } else {
        WHITE
    }
}

const BLACK: PaletteColor = PaletteColor::Rgb((0, 0, 0));
const WHITE: PaletteColor = PaletteColor::Rgb((255, 255, 255));

/// Darken or lighten a title effect color (a waiting-pulse sample, a group highlight or an
/// override) just enough to read at 4.5:1 on the ribbon `background`. Unlike
/// `ribbon_foreground`, it keeps the color's hue instead of falling back to the ribbon's base,
/// so the effect stays visible on the title text.
pub fn readable_ribbon_effect(color: PaletteColor, background: PaletteColor) -> PaletteColor {
    let readable = |color: PaletteColor| contrast_ratio(color, background) >= MIN_RIBBON_CONTRAST;
    if readable(color) {
        return color;
    }
    // Prefer the extreme on the color's own side of the background, so the shade does not cross
    // the background and wash out when that extreme also reads. Otherwise blending toward the
    // better extreme moves luminance monotonically away from the color's side, possibly
    // crossing it. Contrast only falls until the crossing and only rises after it, and the
    // start is unreadable, so the readable blends form one range ending at the extreme (which
    // reads): bisect for its smallest blend.
    let same_side = if palette_luminance(color) <= palette_luminance(background) {
        BLACK
    } else {
        WHITE
    };
    let toward = if readable(same_side) {
        same_side
    } else {
        readable_extreme(background)
    };
    let (mut unreadable, mut readable_at) = (0.0_f32, 1.0_f32);
    for _ in 0..16 {
        let mid = f32::midpoint(unreadable, readable_at);
        if readable(blend(color, toward, mid)) {
            readable_at = mid;
        } else {
            unreadable = mid;
        }
    }
    blend(color, toward, readable_at)
}

fn foreground_color(characters: &str, color: Option<PaletteColor>) -> Vec<TerminalCharacter> {
    styled_characters(characters, |styles| {
        styles.bold = Some(AnsiCode::On);
        if let Some(palette_color) = color {
            styles.foreground = Some(AnsiCode::from(palette_color));
        }
    })
}

fn dimmed_foreground_color(
    characters: &str,
    color: Option<PaletteColor>,
) -> Vec<TerminalCharacter> {
    styled_characters(characters, |styles| {
        styles.dim = Some(AnsiCode::On);
        if let Some(palette_color) = color {
            styles.foreground = Some(AnsiCode::from(palette_color));
        }
    })
}

fn background_color(characters: &str, color: Option<PaletteColor>) -> Vec<TerminalCharacter> {
    styled_characters(characters, |styles| {
        if let Some(palette_color) = color {
            styles.background = Some(AnsiCode::from(palette_color));
            styles.bold(Some(AnsiCode::On));
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ExitStatus {
    Code(i32),
    Exited,
}

#[derive(Clone, PartialEq)]
pub struct StackListEntry {
    pub width: usize,
    pub label: String,
    pub is_selected: bool,
    pub is_emphasized: bool,
    pub stack_is_focused: bool,
    pub border_color: Option<PaletteColor>,
}

/// A sampled 450ms opening wave. Coordinates are the linked panel's, so its halves have
/// the same horizontal phase. Kept in `PaneFrame` so a changed sample invalidates its cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpeningRipple {
    elapsed_ms: u16,
    origin: usize,
    width: usize,
}

impl OpeningRipple {
    pub fn sample(
        start: std::time::Instant,
        now: std::time::Instant,
        origin: usize,
        width: usize,
    ) -> Option<Self> {
        let elapsed = now.saturating_duration_since(start).as_millis();
        (elapsed < 450).then_some(Self {
            elapsed_ms: elapsed as u16,
            origin,
            width,
        })
    }

    fn stroke(self, column: usize) -> &'static str {
        let t = f32::from(self.elapsed_ms) / 450.0;
        let x = column.saturating_sub(self.origin) as f32;
        let front = t * (self.width.max(1) as f32 + 12.0);
        let distance = front - x;
        if !(0.0..12.0).contains(&distance) {
            return boundary_type::HORIZONTAL;
        }
        let amplitude = (distance * std::f32::consts::PI / 12.0).sin() * (1.0 - t);
        if amplitude > 0.45 {
            "∿"
        } else if amplitude > 0.025 {
            "∽"
        } else {
            boundary_type::HORIZONTAL
        }
    }
}

pub struct FrameParams {
    pub focused_client: Option<ClientId>,
    pub is_main_client: bool, // more accurately: is_focused_for_main_client
    /// The color slot of each other client focused on this pane.
    pub other_focused_clients: Vec<Option<ColorSlot>>,
    pub style: Style,
    pub color: Option<PaletteColor>,
    /// Preserve transient frame effects instead of the ordinary ribbon foreground.
    pub use_frame_color_for_title: bool,
    pub other_cursors_exist_in_session: bool,
    pub pane_is_stacked_under: bool,
    pub pane_is_stacked_over: bool,
    pub pane_is_stacked: bool,
    pub should_draw_pane_frames: bool,
    pub titles_style: bool,
    pub pane_is_floating: bool,
    pub show_pinned_indication: bool,
    pub show_scroll_indication: bool,
    pub content_offset: Offset,
    pub mouse_is_hovering_over_pane: bool,
    pub pane_is_selectable: bool,
    pub show_help_text: bool,
    pub highlight_tooltip: Option<String>,
    pub omit_title: bool,
    pub frame_geom_override: Option<PaneGeom>,
    pub stack_list_entry: Option<StackListEntry>,
    pub blank_title: bool,
    pub same_worktree: bool,
    pub mouse_scroll_resize: bool,
    pub dimmed: bool,
    pub guest_choice_indicator: Option<GuestChoiceIndicator>,
    pub opening_ripple: Option<OpeningRipple>,
    /// The cells this client's window draws titles in, when they are not normal ones.
    pub title_density: Option<CellDensity>,
}

/// One row of a frame's title or subtitle in the window's title cells.
#[derive(Clone, Debug)]
pub struct ScaledTitle {
    /// The normal cells it replaces.
    pub x: usize,
    pub y: usize,
    pub cols: usize,
    /// How many of its own cells the row has. The window can cut off the last one.
    pub width: usize,
    /// The row itself, from column and line zero.
    pub chunk: CharacterChunk,
}

/// The scaled titles of a frame once something asked for them. They follow from the rest of the
/// frame, so they take no part in comparing it.
#[derive(Clone, Default)]
struct ScaledTitles(std::cell::OnceCell<Vec<ScaledTitle>>);

impl PartialEq for ScaledTitles {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct PaneFrame {
    pub geom: Viewport,
    pub title: String,
    pub agent_title: crate::ui::agent_title::AgentTitle,
    /// Text and its screen row, after any stack headers.
    pub subtitle: Option<(String, usize)>,
    pub scroll_position: (usize, usize), // (position, length)
    pub style: Style,
    pub color: Option<PaletteColor>,
    use_frame_color_for_title: bool,
    pub focused_client: Option<ClientId>,
    pub is_main_client: bool,
    pub other_cursors_exist_in_session: bool,
    /// The color slot of each other client focused on this pane.
    pub other_focused_clients: Vec<Option<ColorSlot>>,
    exit_status: Option<ExitStatus>,
    is_first_run: bool,
    /// The pane's root process is stopped. Part of the struct rather than looked
    /// up at render time because `PaneFrame` is compared against the last frame
    /// to decide whether to repaint at all.
    is_suspended: bool,
    pane_is_stacked_over: bool,
    pane_is_stacked_under: bool,
    pane_is_stacked: bool,
    should_draw_pane_frames: bool,
    titles_style: bool,
    is_pinned: bool,
    is_floating: bool,
    show_pinned_indication: bool,
    show_scroll_indication: bool,
    content_offset: Offset,
    mouse_is_hovering_over_pane: bool,
    is_selectable: bool,
    show_help_text: bool,
    highlight_tooltip: Option<String>,
    omit_title: bool,
    stack_list_entry: Option<StackListEntry>,
    mouse_scroll_resize: bool,
    dimmed: bool,
    guest_choice_indicator: Option<GuestChoiceIndicator>,
    opening_ripple: Option<OpeningRipple>,
    title_density: Option<CellDensity>,
    /// The columns of `geom` are title cells and not normal ones.
    in_title_cells: bool,
    scaled_titles: ScaledTitles,
}

impl PaneFrame {
    pub fn new(
        geom: Viewport,
        scroll_position: (usize, usize),
        main_title: String,
        frame_params: FrameParams,
    ) -> Self {
        let title = yinz_types::text::clean_string_from_control_and_linebreak(&main_title);
        let title = if frame_params.is_main_client && !title.is_empty() {
            format!("👇 {title}")
        } else {
            title
        };
        PaneFrame {
            geom,
            title,
            agent_title: Default::default(),
            subtitle: None,
            scroll_position,
            style: frame_params.style,
            color: frame_params.color,
            use_frame_color_for_title: frame_params.use_frame_color_for_title,
            focused_client: frame_params.focused_client,
            is_main_client: frame_params.is_main_client,
            other_focused_clients: frame_params.other_focused_clients,
            other_cursors_exist_in_session: frame_params.other_cursors_exist_in_session,
            exit_status: None,
            is_first_run: false,
            is_suspended: false,
            pane_is_stacked_over: frame_params.pane_is_stacked_over,
            pane_is_stacked_under: frame_params.pane_is_stacked_under,
            pane_is_stacked: frame_params.pane_is_stacked,
            should_draw_pane_frames: frame_params.should_draw_pane_frames,
            titles_style: frame_params.titles_style,
            is_pinned: false,
            is_floating: frame_params.pane_is_floating,
            show_pinned_indication: frame_params.show_pinned_indication,
            show_scroll_indication: frame_params.show_scroll_indication,
            content_offset: frame_params.content_offset,
            mouse_is_hovering_over_pane: frame_params.mouse_is_hovering_over_pane,
            is_selectable: frame_params.pane_is_selectable,
            show_help_text: frame_params.show_help_text,
            highlight_tooltip: frame_params.highlight_tooltip,
            omit_title: frame_params.omit_title,
            stack_list_entry: frame_params.stack_list_entry,
            mouse_scroll_resize: frame_params.mouse_scroll_resize,
            dimmed: frame_params.dimmed,
            guest_choice_indicator: frame_params.guest_choice_indicator,
            opening_ripple: frame_params.opening_ripple,
            title_density: frame_params.title_density,
            in_title_cells: false,
            scaled_titles: Default::default(),
        }
    }
    fn title_colors(&self) -> yinz_types::style::StyleDeclaration {
        if self.titles_style {
            let mut colors = if self.is_main_client {
                self.style.colors.ribbon_selected
            } else {
                self.style.colors.ribbon_unselected
            };
            // Resolve every status role against the background that fill_titlebar uses.
            colors.base = ribbon_foreground(colors.base, colors.base, colors.background);
            for emphasis in [
                &mut colors.emphasis_0,
                &mut colors.emphasis_1,
                &mut colors.emphasis_2,
                &mut colors.emphasis_3,
            ] {
                *emphasis = ribbon_foreground(*emphasis, colors.base, colors.background);
            }
            colors
        } else {
            self.style.colors.text_unselected
        }
    }
    fn title_foreground(&self) -> Option<PaletteColor> {
        if self.titles_style {
            let colors = self.title_colors();
            Some(
                self.color
                    .filter(|_| self.use_frame_color_for_title)
                    .map(|color| readable_ribbon_effect(color, colors.background))
                    .unwrap_or(colors.base),
            )
        } else {
            self.color
        }
    }
    fn fill_titlebar(&self, characters: &mut [TerminalCharacter]) {
        if !self.titles_style {
            return;
        }
        let colors = self.title_colors();
        let foreground = self.title_foreground().unwrap_or(colors.base);
        // The whole row is one raised button. A floating pane's title can touch a tiled one's.
        let button = ButtonCell {
            alternate: self.is_floating,
            ..Default::default()
        };
        for character in characters {
            character.styles.update(|styles| {
                styles.button = Some(button);
                // Multiplayer cursor swatches carry an explicit background of their own.
                let uses_ribbon_background =
                    styles.background.is_none() || styles.background == Some(AnsiCode::Reset);
                if uses_ribbon_background {
                    styles.background = Some(colors.background.into());
                }
                if styles.foreground.is_none() || styles.foreground == Some(AnsiCode::Reset) {
                    styles.foreground = Some(foreground.into());
                }
                if uses_ribbon_background {
                    // Indicators and stack decorations can set their own foreground.
                    // Check the final pair, including transient frame highlights.
                    let candidate = match styles.foreground {
                        Some(AnsiCode::RgbCode(rgb)) => PaletteColor::Rgb(rgb),
                        Some(AnsiCode::ColorIndex(index)) => PaletteColor::EightBit(index),
                        _ => foreground,
                    };
                    // Stack decorations drawn in the effect color shade it like the title text
                    // does, so the effect does not drop to the base on part of the ribbon.
                    // `foreground` already holds that shade.
                    let is_title_effect =
                        self.use_frame_color_for_title && self.color == Some(candidate);
                    styles.foreground = Some(
                        if is_title_effect {
                            foreground
                        } else {
                            ribbon_foreground(candidate, colors.base, colors.background)
                        }
                        .into(),
                    );
                    styles.dim = Some(AnsiCode::Reset);
                }
            });
        }
    }
    fn horizontal(&self, column: usize) -> &'static str {
        // The ripple moves over normal columns.
        let column = match self.title_density.filter(|_| self.in_title_cells) {
            Some(density) => {
                let (normal, own) = (density.normal.0.max(1), density.cell.0);
                self.geom.x
                    + column.saturating_sub(self.geom.x) * usize::from(own) / usize::from(normal)
            },
            None => column,
        };
        self.opening_ripple
            .filter(|_| self.should_draw_pane_frames && self.geom.rows > 1 && self.geom.cols > 2)
            .map(|ripple| ripple.stroke(column))
            .unwrap_or(boundary_type::HORIZONTAL)
    }

    pub fn is_pinned(mut self, is_pinned: bool) -> Self {
        self.is_pinned = is_pinned;
        self
    }
    pub fn add_exit_status(&mut self, exit_status: Option<i32>) {
        self.exit_status = match exit_status {
            Some(exit_status) => Some(ExitStatus::Code(exit_status)),
            None => Some(ExitStatus::Exited),
        };
    }
    pub fn indicate_suspended(&mut self) {
        self.is_suspended = true;
    }
    pub fn indicate_first_run(&mut self) {
        self.is_first_run = true;
    }
    fn client_cursor(&self, slot: Option<ColorSlot>) -> Vec<TerminalCharacter> {
        let color = slot.map(|slot| slot.colors(self.style.colors.multiplayer_user_colors));
        background_color(" ", color.map(|c| c.0))
    }
    fn get_corner(&self, corner: &'static str) -> &'static str {
        let corner = if !self.should_draw_pane_frames
            && (corner == boundary_type::TOP_LEFT || corner == boundary_type::TOP_RIGHT)
        {
            boundary_type::HORIZONTAL
        } else if self.pane_is_stacked_under && corner == boundary_type::TOP_RIGHT {
            boundary_type::BOTTOM_RIGHT
        } else if self.pane_is_stacked_under && corner == boundary_type::TOP_LEFT {
            boundary_type::BOTTOM_LEFT
        } else {
            corner
        };
        if self.style.rounded_corners {
            match corner {
                boundary_type::TOP_RIGHT => boundary_type::TOP_RIGHT_ROUND,
                boundary_type::TOP_LEFT => boundary_type::TOP_LEFT_ROUND,
                boundary_type::BOTTOM_RIGHT => boundary_type::BOTTOM_RIGHT_ROUND,
                boundary_type::BOTTOM_LEFT => boundary_type::BOTTOM_LEFT_ROUND,
                _ => corner,
            }
        } else {
            corner
        }
    }
    fn render_title_right_side(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        // string and length because of color
        let has_scroll = self.show_scroll_indication
            && (self.scroll_position.0 > 0 || self.scroll_position.1 > 0);
        if has_scroll && self.is_selectable {
            let pin_indication =
                if self.is_floating && self.is_selectable && self.show_pinned_indication {
                    self.render_pinned_indication(max_length)
                } else {
                    None
                }; // no pin indication for tiled panes
            let space_for_scroll_indication = pin_indication
                .as_ref()
                .map(|(_, length)| max_length.saturating_sub(*length + 1))
                .unwrap_or(max_length);
            let scroll_indication = self.render_scroll_indication(space_for_scroll_indication);
            match (pin_indication, scroll_indication) {
                (
                    Some((mut pin_indication, pin_indication_len)),
                    Some((mut scroll_indication, scroll_indication_len)),
                ) => {
                    let mut characters: Vec<_> = std::mem::take(&mut scroll_indication);
                    let mut separator = foreground_color("|", self.color);
                    characters.append(&mut separator);
                    characters.append(&mut pin_indication);
                    Some((characters, pin_indication_len + scroll_indication_len + 1))
                },
                (Some(pin_indication), None) => Some(pin_indication),
                (None, Some(scroll_indication)) => Some(scroll_indication),
                _ => None,
            }
        } else if self.is_floating && self.is_selectable && self.show_pinned_indication {
            self.render_pinned_indication(max_length)
        } else {
            None
        }
    }
    fn render_scroll_indication(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        let prefix = " SCROLL: ";
        let full_indication = format!(" {}/{} ", self.scroll_position.0, self.scroll_position.1);
        let short_indication = format!(" {} ", self.scroll_position.0);
        let full_indication_len = full_indication.chars().count();
        let short_indication_len = short_indication.chars().count();
        let prefix_len = prefix.chars().count();
        if prefix_len + full_indication_len <= max_length {
            Some((
                foreground_color(&format!("{}{}", prefix, full_indication), self.color),
                prefix_len + full_indication_len,
            ))
        } else if full_indication_len <= max_length {
            Some((
                foreground_color(&full_indication, self.color),
                full_indication_len,
            ))
        } else if short_indication_len <= max_length {
            Some((
                foreground_color(&short_indication, self.color),
                short_indication_len,
            ))
        } else {
            None
        }
    }
    fn render_pinned_indication(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        let is_checked = if self.is_pinned { '+' } else { ' ' };
        let full_indication = format!(" PIN [{}] ", is_checked);
        let full_indication_len = full_indication.chars().count();
        if full_indication_len <= max_length {
            Some((
                foreground_color(&full_indication, self.color),
                full_indication_len,
            ))
        } else {
            None
        }
    }
    fn render_my_focus(&self, max_length: usize) -> Option<(Vec<TerminalCharacter>, usize)> {
        let mut left_separator = foreground_color(boundary_type::VERTICAL_LEFT, self.color);
        let mut right_separator = foreground_color(boundary_type::VERTICAL_RIGHT, self.color);
        let full_indication_text = "MY FOCUS";
        let mut full_indication = vec![];
        full_indication.append(&mut left_separator);
        full_indication.push(EMPTY_TERMINAL_CHARACTER);
        full_indication.append(&mut foreground_color(full_indication_text, self.color));
        full_indication.push(EMPTY_TERMINAL_CHARACTER);
        full_indication.append(&mut right_separator);
        let full_indication_len = full_indication_text.width() + 4; // 2 for separators 2 for padding
        let short_indication_text = "ME";
        let mut short_indication = vec![];
        short_indication.append(&mut left_separator);
        short_indication.push(EMPTY_TERMINAL_CHARACTER);
        short_indication.append(&mut foreground_color(short_indication_text, self.color));
        short_indication.push(EMPTY_TERMINAL_CHARACTER);
        short_indication.append(&mut right_separator);
        let short_indication_len = short_indication_text.width() + 4; // 2 for separators 2 for padding
        if full_indication_len <= max_length {
            Some((full_indication, full_indication_len))
        } else if short_indication_len <= max_length {
            Some((short_indication, short_indication_len))
        } else {
            None
        }
    }
    fn render_my_and_others_focus(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        let mut left_separator = foreground_color(boundary_type::VERTICAL_LEFT, self.color);
        let mut right_separator = foreground_color(boundary_type::VERTICAL_RIGHT, self.color);
        let full_indication_text = "MY FOCUS AND:";
        let short_indication_text = "+";
        let mut full_indication = foreground_color(full_indication_text, self.color);
        let mut full_indication_len = full_indication_text.width();
        let mut short_indication = foreground_color(short_indication_text, self.color);
        let mut short_indication_len = short_indication_text.width();
        for slot in &self.other_focused_clients {
            let mut text = self.client_cursor(*slot);
            full_indication_len += 2;
            full_indication.push(EMPTY_TERMINAL_CHARACTER);
            full_indication.append(&mut text.clone());
            short_indication_len += 2;
            short_indication.push(EMPTY_TERMINAL_CHARACTER);
            short_indication.append(&mut text);
        }
        if full_indication_len + 4 <= max_length {
            // 2 for separators, 2 for padding
            let mut ret = vec![];
            ret.append(&mut left_separator);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut full_indication);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut right_separator);
            Some((ret, full_indication_len + 4))
        } else if short_indication_len + 4 <= max_length {
            // 2 for separators, 2 for padding
            let mut ret = vec![];
            ret.append(&mut left_separator);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut short_indication);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut right_separator);
            Some((ret, short_indication_len + 4))
        } else {
            None
        }
    }
    fn render_other_focused_users(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        let mut left_separator = foreground_color(boundary_type::VERTICAL_LEFT, self.color);
        let mut right_separator = foreground_color(boundary_type::VERTICAL_RIGHT, self.color);
        let full_indication_text = if self.other_focused_clients.len() == 1 {
            "FOCUSED USER:"
        } else {
            "FOCUSED USERS:"
        };
        let middle_indication_text = "U:";
        let mut full_indication = foreground_color(full_indication_text, self.color);
        let mut full_indication_len = full_indication_text.width();
        let mut middle_indication = foreground_color(middle_indication_text, self.color);
        let mut middle_indication_len = middle_indication_text.width();
        let mut short_indication = vec![];
        let mut short_indication_len = 0;
        for slot in &self.other_focused_clients {
            let mut text = self.client_cursor(*slot);
            full_indication_len += 2;
            full_indication.push(EMPTY_TERMINAL_CHARACTER);
            full_indication.append(&mut text.clone());
            middle_indication_len += 2;
            middle_indication.push(EMPTY_TERMINAL_CHARACTER);
            middle_indication.append(&mut text.clone());
            short_indication_len += 2;
            short_indication.push(EMPTY_TERMINAL_CHARACTER);
            short_indication.append(&mut text);
        }
        if full_indication_len + 4 <= max_length {
            // 2 for separators, 2 for padding
            let mut ret = vec![];
            ret.append(&mut left_separator);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut full_indication);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut right_separator);
            Some((ret, full_indication_len + 4))
        } else if middle_indication_len + 4 <= max_length {
            // 2 for separators, 2 for padding
            let mut ret = vec![];
            ret.append(&mut left_separator);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut middle_indication);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut right_separator);
            Some((ret, middle_indication_len + 4))
        } else if short_indication_len + 4 <= max_length {
            // 2 for separators, 2 for padding
            let mut ret = vec![];
            ret.append(&mut left_separator);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut short_indication);
            ret.push(EMPTY_TERMINAL_CHARACTER);
            ret.append(&mut right_separator);
            Some((ret, short_indication_len + 4))
        } else {
            None
        }
    }
    fn render_title_middle(&self, max_length: usize) -> Option<(Vec<TerminalCharacter>, usize)> {
        // string and length because of color
        let renders_exit_status_in_title = self.pane_is_stacked_under
            || self.pane_is_stacked_over
            || !self.should_draw_pane_frames;
        if renders_exit_status_in_title && self.exit_status.is_some() {
            let (first_part, first_part_len) = self.first_exited_held_title_part_full(true);
            return if first_part_len <= max_length {
                Some((first_part, first_part_len))
            } else {
                None
            };
        }
        if self.is_main_client
            && self.other_focused_clients.is_empty()
            && !self.other_cursors_exist_in_session
        {
            None
        } else if self.is_main_client
            && self.other_focused_clients.is_empty()
            && self.other_cursors_exist_in_session
        {
            self.render_my_focus(max_length)
        } else if self.is_main_client && !self.other_focused_clients.is_empty() {
            self.render_my_and_others_focus(max_length)
        } else if !self.other_focused_clients.is_empty() {
            self.render_other_focused_users(max_length)
        } else {
            None
        }
    }
    fn render_title_left_side(&self, max_length: usize) -> Option<(Vec<TerminalCharacter>, usize)> {
        // Status colors must come from the same declaration as the title background.
        let colors = self.title_colors();
        let title_color = self
            .agent_title
            .title_color(colors)
            .or(self.title_foreground());
        let Some(marker) = self.agent_title.marker() else {
            return self.render_title_text(max_length, title_color);
        };
        if max_length == 0 {
            return None;
        }
        // Reserve the status before truncating the title, including single-column frames.
        let prefix = if max_length == 1 {
            marker.to_owned()
        } else {
            format!(" {marker}")
        };
        let mut characters = foreground_color(&prefix, Some(self.agent_title.marker_color(colors)));
        let mut length = prefix.width();
        let remaining = max_length - length;
        if remaining <= 6 {
            let text = format!(" {} ", self.title);
            let mut used = 0;
            let text: String = text
                .chars()
                .take_while(|ch| {
                    used += ch.width().unwrap_or(0);
                    used <= remaining
                })
                .collect();
            length += text.width();
            characters.extend(foreground_color(&text, title_color));
        } else if let Some((text, width)) = self.render_title_text(remaining, title_color) {
            length += width;
            characters.extend(text);
        }
        Some((characters, length))
    }

    fn render_title_text(
        &self,
        max_length: usize,
        color: Option<PaletteColor>,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        let middle_truncated_sign = "[..]";
        let middle_truncated_sign_long = "[...]";
        let full_text = format!(" {} ", self.title);
        if max_length <= 6 || self.title.is_empty() {
            None
        } else if full_text.width() <= max_length {
            Some((foreground_color(&full_text, color), full_text.width()))
        } else {
            let length_of_each_half = (max_length - middle_truncated_sign.width()) / 2;

            let mut first_part: String = String::new();
            for char in full_text.chars() {
                if first_part.width() + char.width().unwrap_or(0) > length_of_each_half {
                    break;
                } else {
                    first_part.push(char);
                }
            }

            let mut second_part: String = String::new();
            for char in full_text.chars().rev() {
                if second_part.width() + char.width().unwrap_or(0) > length_of_each_half {
                    break;
                } else {
                    second_part.insert(0, char);
                }
            }

            let (title_left_side, title_length) = if first_part.width()
                + middle_truncated_sign.width()
                + second_part.width()
                < max_length
            {
                // this means we lost 1 character when dividing the total length into halves
                (
                    format!(
                        "{}{}{}",
                        first_part, middle_truncated_sign_long, second_part
                    ),
                    first_part.width() + middle_truncated_sign_long.width() + second_part.width(),
                )
            } else {
                (
                    format!("{}{}{}", first_part, middle_truncated_sign, second_part),
                    first_part.width() + middle_truncated_sign.width() + second_part.width(),
                )
            };
            Some((foreground_color(&title_left_side, color), title_length))
        }
    }
    fn three_part_title_line(
        &self,
        mut left_side: Vec<TerminalCharacter>,
        left_side_len: &usize,
        mut middle: Vec<TerminalCharacter>,
        middle_len: &usize,
        mut right_side: Vec<TerminalCharacter>,
        right_side_len: &usize,
    ) -> Vec<TerminalCharacter> {
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let mut title_line = vec![];
        let left_side_start_position = self.geom.x + 1;
        let middle_start_position = self.geom.x + (total_title_length / 2) - (middle_len / 2) + 1;
        let right_side_start_position =
            (self.geom.x + self.geom.cols - 1).saturating_sub(*right_side_len);

        let mut col = self.geom.x;
        loop {
            if col == self.geom.x {
                title_line.append(&mut foreground_color(
                    self.get_corner(boundary_type::TOP_LEFT),
                    self.color,
                ));
            } else if col == self.geom.x + self.geom.cols - 1 {
                title_line.append(&mut foreground_color(
                    self.get_corner(boundary_type::TOP_RIGHT),
                    self.color,
                ));
            } else if col == left_side_start_position {
                title_line.append(&mut left_side);
                col += left_side_len;
                continue;
            } else if col == middle_start_position {
                title_line.append(&mut middle);
                col += middle_len;
                continue;
            } else if col == right_side_start_position {
                title_line.append(&mut right_side);
                col += right_side_len;
                continue;
            } else {
                title_line.append(&mut foreground_color(self.horizontal(col), self.color));
            }
            if col == self.geom.x + self.geom.cols - 1 {
                break;
            }
            col += 1;
        }
        title_line
    }
    fn left_and_middle_title_line(
        &self,
        mut left_side: Vec<TerminalCharacter>,
        left_side_len: &usize,
        mut middle: Vec<TerminalCharacter>,
        middle_len: &usize,
    ) -> Vec<TerminalCharacter> {
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let mut title_line = vec![];
        let left_side_start_position = self.geom.x + 1;
        let middle_start_position = self.geom.x + (total_title_length / 2) - (*middle_len / 2) + 1;

        let mut col = self.geom.x;
        loop {
            if col == self.geom.x {
                title_line.append(&mut foreground_color(
                    self.get_corner(boundary_type::TOP_LEFT),
                    self.color,
                ));
            } else if col == self.geom.x + self.geom.cols - 1 {
                title_line.append(&mut foreground_color(
                    self.get_corner(boundary_type::TOP_RIGHT),
                    self.color,
                ));
            } else if col == left_side_start_position {
                title_line.append(&mut left_side);
                col += *left_side_len;
                continue;
            } else if col == middle_start_position {
                title_line.append(&mut middle);
                col += *middle_len;
                continue;
            } else {
                title_line.append(&mut foreground_color(self.horizontal(col), self.color));
            }
            if col == self.geom.x + self.geom.cols - 1 {
                break;
            }
            col += 1;
        }
        title_line
    }
    fn middle_only_title_line(
        &self,
        mut middle: Vec<TerminalCharacter>,
        middle_len: &usize,
    ) -> Vec<TerminalCharacter> {
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let mut title_line = vec![];
        let middle_start_position = self.geom.x + (total_title_length / 2) - (*middle_len / 2) + 1;

        let mut col = self.geom.x;
        loop {
            if col == self.geom.x {
                title_line.append(&mut foreground_color(
                    self.get_corner(boundary_type::TOP_LEFT),
                    self.color,
                ));
            } else if col == self.geom.x + self.geom.cols - 1 {
                title_line.append(&mut foreground_color(
                    self.get_corner(boundary_type::TOP_RIGHT),
                    self.color,
                ));
            } else if col == middle_start_position {
                title_line.append(&mut middle);
                col += *middle_len;
                continue;
            } else {
                title_line.append(&mut foreground_color(self.horizontal(col), self.color));
            }
            if col == self.geom.x + self.geom.cols - 1 {
                break;
            }
            col += 1;
        }
        title_line
    }
    fn two_part_title_line(
        &self,
        mut left_side: Vec<TerminalCharacter>,
        left_side_len: &usize,
        mut right_side: Vec<TerminalCharacter>,
        right_side_len: &usize,
    ) -> Vec<TerminalCharacter> {
        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::TOP_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::TOP_RIGHT), self.color);
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let mut middle = String::new();
        for col in *left_side_len..total_title_length.saturating_sub(*right_side_len) {
            middle.push_str(self.horizontal(self.geom.x + 1 + col));
        }
        let mut ret = vec![];
        ret.append(&mut left_boundary);
        ret.append(&mut left_side);
        ret.append(&mut foreground_color(&middle, self.color));
        ret.append(&mut right_side);
        ret.append(&mut right_boundary);
        ret
    }
    fn left_only_title_line(
        &self,
        mut left_side: Vec<TerminalCharacter>,
        left_side_len: &usize,
    ) -> Vec<TerminalCharacter> {
        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::TOP_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::TOP_RIGHT), self.color);
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let mut middle_padding = String::new();
        for col in *left_side_len..total_title_length {
            middle_padding.push_str(self.horizontal(self.geom.x + 1 + col));
        }
        let mut ret = vec![];
        ret.append(&mut left_boundary);
        ret.append(&mut left_side);
        ret.append(&mut foreground_color(&middle_padding, self.color));
        ret.append(&mut right_boundary);
        ret
    }
    fn empty_title_line(&self) -> Vec<TerminalCharacter> {
        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::TOP_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::TOP_RIGHT), self.color);
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let mut middle_padding = String::new();
        for col in 0..total_title_length {
            middle_padding.push_str(self.horizontal(self.geom.x + 1 + col));
        }
        let mut ret = vec![];
        ret.append(&mut left_boundary);
        ret.append(&mut foreground_color(&middle_padding, self.color));
        ret.append(&mut right_boundary);
        ret
    }
    fn title_line_with_middle(
        &self,
        middle: Vec<TerminalCharacter>,
        middle_len: &usize,
    ) -> Vec<TerminalCharacter> {
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let length_of_each_side = total_title_length.saturating_sub(*middle_len + 2) / 2;
        if length_of_each_side == 0 && self.agent_title.marker().is_some() {
            return self.title_line_without_middle();
        }
        let left_side = self.render_title_left_side(length_of_each_side);
        let right_side = self.render_title_right_side(length_of_each_side);

        match (left_side, right_side) {
            (Some((left_side, left_side_len)), Some((right_side, right_side_len))) => self
                .three_part_title_line(
                    left_side,
                    &left_side_len,
                    middle,
                    middle_len,
                    right_side,
                    &right_side_len,
                ),
            (Some((left_side, left_side_len)), None) => {
                self.left_and_middle_title_line(left_side, &left_side_len, middle, middle_len)
            },
            _ => self.middle_only_title_line(middle, middle_len),
        }
    }
    fn title_line_without_middle(&self) -> Vec<TerminalCharacter> {
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let left_side = self.render_title_left_side(total_title_length);
        let right_side = left_side.as_ref().and_then(|(_left_side, left_side_len)| {
            let space_left = total_title_length.saturating_sub(*left_side_len + 1); // 1 for a middle separator
            self.render_title_right_side(space_left)
        });
        match (left_side, right_side) {
            (Some((left_side, left_side_len)), Some((right_side, right_side_len))) => {
                self.two_part_title_line(left_side, &left_side_len, right_side, &right_side_len)
            },
            (Some((left_side, left_side_len)), None) => {
                self.left_only_title_line(left_side, &left_side_len)
            },
            _ => self.empty_title_line(),
        }
    }
    fn render_title(&self) -> Result<Vec<TerminalCharacter>> {
        let total_title_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners

        self.render_title_middle(total_title_length)
            .map(|(middle, middle_length)| self.title_line_with_middle(middle, &middle_length))
            .or_else(|| Some(self.title_line_without_middle()))
            .with_context(|| format!("failed to render title '{}'", self.title))
    }
    fn render_stack_list_entry(&self, entry: &StackListEntry) -> Vec<TerminalCharacter> {
        let usable_cols = self.geom.cols;
        let selection_marker = "> ";
        let marker_width = selection_marker.width();
        let corner_padding = 1;
        let corner_overhead = 2 * (1 + corner_padding);
        let inner_width = entry
            .width
            .min(usable_cols.saturating_sub(marker_width + corner_overhead));
        let label = self.agent_title.marker().map_or_else(
            || entry.label.clone(),
            |marker| format!("{marker} {}", entry.label),
        );
        let content = if inner_width == 1 && self.agent_title.marker().is_some() {
            self.agent_title.marker().unwrap_or_default().to_owned()
        } else if label.width() <= inner_width {
            label.clone()
        } else {
            let truncation_budget = inner_width.saturating_sub(1);
            let mut truncated = String::new();
            for character in label.chars() {
                if truncated.width() + character.width().unwrap_or(0) > truncation_budget {
                    break;
                }
                truncated.push(character);
            }
            truncated.push('…');
            truncated
        };
        let full_width_entry_length = marker_width + corner_overhead + inner_width;
        let entry_start = usable_cols.saturating_sub(full_width_entry_length) / 2;
        let left_budget = entry_start;
        let (mut focus_part, focus_length) = self
            .bracketed_focus_indicator(left_budget)
            .unwrap_or((vec![], 0));
        let mut line = Vec::with_capacity(usable_cols);
        line.append(&mut focus_part);
        line.extend(repeat_n(
            EMPTY_TERMINAL_CHARACTER,
            left_budget.saturating_sub(focus_length),
        ));
        let unfocused_color = if self.titles_style {
            self.title_foreground()
        } else {
            self.style.colors.frame_unselected.map(|frame| frame.base)
        };
        let style_entry_text = |text: &str| {
            if entry.is_selected || entry.is_emphasized {
                foreground_color(text, self.title_foreground())
            } else if entry.stack_is_focused {
                foreground_color(text, unfocused_color)
            } else {
                dimmed_foreground_color(text, unfocused_color)
            }
        };
        if entry.is_selected {
            line.append(&mut foreground_color(selection_marker, None));
        } else {
            line.extend(repeat_n(EMPTY_TERMINAL_CHARACTER, marker_width));
        }
        line.append(&mut foreground_color(
            boundary_type::VERTICAL,
            entry.border_color,
        ));
        line.extend(repeat_n(EMPTY_TERMINAL_CHARACTER, corner_padding));
        // Status colors must come from the same declaration as the title background.
        let colors = self.title_colors();
        let mut text = style_entry_text(&content);
        for (index, character) in text.iter_mut().enumerate() {
            let color = if index == 0 && self.agent_title.marker().is_some() {
                Some(self.agent_title.marker_color(colors))
            } else {
                self.agent_title.title_color(colors)
            };
            if let Some(color) = color {
                character.styles.update(|styles| {
                    styles.foreground = Some(color.into());
                    styles.dim = Some(AnsiCode::Reset);
                });
            }
        }
        line.append(&mut text);
        let content_padding = inner_width.saturating_sub(content.width());
        line.extend(repeat_n(EMPTY_TERMINAL_CHARACTER, content_padding));
        line.extend(repeat_n(EMPTY_TERMINAL_CHARACTER, corner_padding));
        line.append(&mut foreground_color(
            boundary_type::VERTICAL,
            entry.border_color,
        ));
        let mut occupied_columns = entry_start + full_width_entry_length;
        let (mut scroll_part, scroll_length) = self
            .bracketed_scroll_indicator(usable_cols.saturating_sub(occupied_columns))
            .unwrap_or((vec![], 0));
        if self.exit_status.is_some() {
            let (mut exit_part, exit_length) = self.first_exited_held_title_part_full(true);
            if occupied_columns + 1 + exit_length + scroll_length <= usable_cols {
                line.push(EMPTY_TERMINAL_CHARACTER);
                line.append(&mut exit_part);
                occupied_columns += 1 + exit_length;
            }
        }
        while occupied_columns < usable_cols.saturating_sub(scroll_length) {
            line.push(EMPTY_TERMINAL_CHARACTER);
            occupied_columns += 1;
        }
        line.append(&mut scroll_part);
        line
    }
    fn render_one_line_title(&self) -> Result<Vec<TerminalCharacter>> {
        if self.should_draw_pane_frames {
            let total_title_length = self.geom.cols.saturating_sub(2);
            return self
                .render_title_middle(total_title_length)
                .map(|(middle, middle_length)| self.title_line_with_middle(middle, &middle_length))
                .or_else(|| Some(self.title_line_without_middle()))
                .with_context(|| format!("failed to render title '{}'", self.title));
        }

        let width = self.geom.cols;
        let title = self.bracketed_pane_title(width);
        let title_length = title.as_ref().map(|(_, length)| *length).unwrap_or(0);
        let side_budget = width.saturating_sub(title_length) / 2;
        let focus = self.bracketed_focus_indicator(side_budget);
        let focus_length = focus.as_ref().map(|(_, length)| *length).unwrap_or(0);
        let right_budget = width.saturating_sub(focus_length + title_length);
        let right = self.bracketed_scroll_indicator(right_budget);
        Ok(self.compose_bracketed_title(focus, title, right))
    }
    fn bracketed_title_part(&self, content: &str) -> (Vec<TerminalCharacter>, usize) {
        let text = format!(" [ {} ] ", content);
        (
            foreground_color(&text, self.title_foreground()),
            text.width(),
        )
    }
    fn bracketed_title_part_from_characters(
        &self,
        mut content: Vec<TerminalCharacter>,
        content_length: usize,
    ) -> (Vec<TerminalCharacter>, usize) {
        let mut part = foreground_color(" [ ", self.title_foreground());
        part.append(&mut content);
        part.append(&mut foreground_color(" ] ", self.title_foreground()));
        (part, content_length + 6)
    }
    fn plain_title_part(&self, content: &str) -> (Vec<TerminalCharacter>, usize) {
        let text = format!(" {} ", content);
        (
            foreground_color(&text, self.title_foreground()),
            text.width(),
        )
    }
    fn bracketed_pane_title(&self, max_length: usize) -> Option<(Vec<TerminalCharacter>, usize)> {
        if self.agent_title.state.is_some() {
            let exit = self
                .exit_status
                .is_some()
                .then(|| self.first_exited_held_title_part_full(true))
                .filter(|(_, length)| *length < max_length);
            let exit_length = exit.as_ref().map_or(0, |(_, length)| *length);
            let (mut title, mut length) =
                self.render_title_left_side(max_length.saturating_sub(exit_length))?;
            if let Some((part, width)) = exit {
                title.extend(part);
                length += width;
            }
            return Some((title, length));
        }
        let title_padding = 2;
        if self.title.is_empty() || max_length <= title_padding {
            return None;
        }
        let exit_part = self
            .exit_status
            .is_some()
            .then(|| self.first_exited_held_title_part_full(true));
        let exit_length = exit_part.as_ref().map(|(_, length)| *length).unwrap_or(0);
        let content_max_length = max_length.saturating_sub(title_padding + exit_length);
        let content = if self.title.width() <= content_max_length {
            self.title.clone()
        } else {
            let truncation_budget = content_max_length.saturating_sub(1);
            let mut truncated = String::new();
            for character in self.title.chars() {
                if truncated.width() + character.width().unwrap_or(0) > truncation_budget {
                    break;
                }
                truncated.push(character);
            }
            truncated.push('…');
            truncated
        };
        let (mut part, mut length) = self.plain_title_part(&content);
        // Status colors must come from the same declaration as the title background.
        let colors = self.title_colors();
        if let Some(color) = self.agent_title.title_color(colors) {
            for character in &mut part {
                character
                    .styles
                    .update(|styles| styles.foreground = Some(color.into()));
            }
        }
        if let Some((mut exit, exit_length)) = exit_part {
            part.append(&mut exit);
            length += exit_length;
        }
        Some((part, length))
    }
    fn bracketed_scroll_indicator(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        let has_scroll = self.show_scroll_indication
            && (self.scroll_position.0 > 0 || self.scroll_position.1 > 0);
        if !(has_scroll && self.is_selectable) {
            return None;
        }
        let full_indication = format!(
            "SCROLL: {}/{}",
            self.scroll_position.0, self.scroll_position.1
        );
        let (full_part, full_length) = self.bracketed_title_part(&full_indication);
        if full_length <= max_length {
            return Some((full_part, full_length));
        }
        let short_indication = format!("{}/{}", self.scroll_position.0, self.scroll_position.1);
        let (short_part, short_length) = self.bracketed_title_part(&short_indication);
        if short_length <= max_length {
            return Some((short_part, short_length));
        }
        None
    }
    fn bracketed_focus_indicator(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        if self.is_main_client
            && self.other_focused_clients.is_empty()
            && !self.other_cursors_exist_in_session
        {
            let (part, length) = self.plain_title_part("👇");
            (self.stack_list_entry.is_some() && length <= max_length).then_some((part, length))
        } else if self.is_main_client
            && self.other_focused_clients.is_empty()
            && self.other_cursors_exist_in_session
        {
            let (full_part, full_length) = self.bracketed_title_part("MY FOCUS");
            if full_length <= max_length {
                Some((full_part, full_length))
            } else {
                let (short_part, short_length) = self.bracketed_title_part("ME");
                (short_length <= max_length).then_some((short_part, short_length))
            }
        } else if self.is_main_client && !self.other_focused_clients.is_empty() {
            self.bracketed_focused_users("MY FOCUS AND:", "+", max_length)
        } else if !self.other_focused_clients.is_empty() {
            let full_label = if self.other_focused_clients.len() == 1 {
                "FOCUSED USER:"
            } else {
                "FOCUSED USERS:"
            };
            self.bracketed_focused_users(full_label, "U:", max_length)
        } else {
            None
        }
    }
    fn focused_users_part(&self, label: &str) -> (Vec<TerminalCharacter>, usize) {
        let mut content = foreground_color(label, self.title_foreground());
        let mut content_length = label.width();
        for slot in &self.other_focused_clients {
            content.push(EMPTY_TERMINAL_CHARACTER);
            content.append(&mut self.client_cursor(*slot));
            content_length += 2;
        }
        self.bracketed_title_part_from_characters(content, content_length)
    }
    fn focused_users_cursors_part(&self) -> (Vec<TerminalCharacter>, usize) {
        let mut content = vec![];
        let mut content_length = 0;
        for slot in &self.other_focused_clients {
            if content_length > 0 {
                content.push(EMPTY_TERMINAL_CHARACTER);
                content_length += 1;
            }
            content.append(&mut self.client_cursor(*slot));
            content_length += 1;
        }
        self.bracketed_title_part_from_characters(content, content_length)
    }
    fn bracketed_focused_users(
        &self,
        full_label: &str,
        short_label: &str,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        let (full_part, full_length) = self.focused_users_part(full_label);
        if full_length <= max_length {
            return Some((full_part, full_length));
        }
        let (short_part, short_length) = self.focused_users_part(short_label);
        if short_length <= max_length {
            return Some((short_part, short_length));
        }
        let (cursors_part, cursors_length) = self.focused_users_cursors_part();
        (cursors_length <= max_length).then_some((cursors_part, cursors_length))
    }
    fn compose_bracketed_title(
        &self,
        left: Option<(Vec<TerminalCharacter>, usize)>,
        middle: Option<(Vec<TerminalCharacter>, usize)>,
        right: Option<(Vec<TerminalCharacter>, usize)>,
    ) -> Vec<TerminalCharacter> {
        let width = self.geom.cols;
        let left_length = left.as_ref().map(|(_, length)| *length).unwrap_or(0);
        let middle_length = middle.as_ref().map(|(_, length)| *length).unwrap_or(0);
        let right_length = right.as_ref().map(|(_, length)| *length).unwrap_or(0);
        let centered_start = (width / 2)
            .saturating_sub(middle_length / 2)
            .max(left_length);
        let middle_start = if middle.is_some() {
            if right_length > 0 {
                let scroll_start = width.saturating_sub(right_length);
                let centered_end = centered_start + middle_length;
                if centered_end > scroll_start {
                    scroll_start.saturating_sub(middle_length).max(left_length)
                } else {
                    centered_start
                }
            } else {
                centered_start
            }
        } else {
            left_length
        };
        let middle_end = if middle.is_some() {
            middle_start + middle_length
        } else {
            left_length
        };
        let right_start = width.saturating_sub(right_length).max(middle_end);
        let fill_character = if self.pane_is_stacked {
            foreground_color(boundary_type::HORIZONTAL, self.color)
                .into_iter()
                .next()
                .unwrap_or(EMPTY_TERMINAL_CHARACTER)
        } else {
            EMPTY_TERMINAL_CHARACTER
        };
        let mut placements: Vec<(usize, Vec<TerminalCharacter>, usize)> = vec![];
        if let Some((characters, length)) = left {
            placements.push((0, characters, length));
        }
        if let Some((characters, length)) = middle {
            placements.push((middle_start, characters, length));
        }
        if let Some((characters, length)) = right {
            placements.push((right_start, characters, length));
        }
        let mut title_line = vec![];
        let mut col = 0;
        while col < width {
            if let Some(index) = placements.iter().position(|(start, _, _)| *start == col) {
                let (_, mut characters, length) = placements.remove(index);
                title_line.append(&mut characters);
                col += length;
            } else {
                title_line.push(fill_character.clone());
                col += 1;
            }
        }
        title_line
    }
    fn render_highlight_tooltip_undertitle(&self) -> Result<Vec<TerminalCharacter>> {
        let max_undertitle_length = self.geom.cols.saturating_sub(2);

        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_RIGHT), self.color);

        let tooltip_text = self.highlight_tooltip.as_deref().unwrap_or("");
        let text = format!(" Alt <Click> - {} ", tooltip_text);
        let mut text_characters = foreground_color(&text, self.color);
        let text_len = text_characters.iter().map(TerminalCharacter::width).sum();
        if text_len > max_undertitle_length {
            return Ok(self.empty_undertitle(max_undertitle_length));
        }

        let padding_len = max_undertitle_length.saturating_sub(text_len);
        let mut padding = String::new();
        for col in 0..padding_len {
            padding.push_str(self.horizontal(self.geom.x + 1 + text_len + col));
        }

        let mut ret = vec![];
        ret.append(&mut left_boundary);
        ret.append(&mut text_characters);
        ret.append(&mut foreground_color(&padding, self.color));
        ret.append(&mut right_boundary);
        Ok(ret)
    }
    fn render_help_text_undertitle(&self) -> Result<Vec<TerminalCharacter>> {
        let max_undertitle_length = self.geom.cols.saturating_sub(2);

        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_RIGHT), self.color);

        // Try different versions of the help text from longest to shortest
        let (mut help_text_characters, help_text_len) = if let Some((chars, len)) =
            self.help_text_version_full(max_undertitle_length)
        {
            (chars, len)
        } else if let Some((chars, len)) = self.help_text_version_medium(max_undertitle_length) {
            (chars, len)
        } else if let Some((chars, len)) = self.help_text_version_short(max_undertitle_length) {
            (chars, len)
        } else {
            return Ok(self.empty_undertitle(max_undertitle_length));
        };

        let padding_len = max_undertitle_length.saturating_sub(help_text_len);
        let mut padding = String::new();
        for col in 0..padding_len {
            padding.push_str(self.horizontal(self.geom.x + 1 + help_text_len + col));
        }

        let mut ret = vec![];
        ret.append(&mut left_boundary);
        ret.append(&mut help_text_characters);
        ret.append(&mut foreground_color(&padding, self.color));
        ret.append(&mut right_boundary);
        Ok(ret)
    }

    fn help_text_version_full(&self, max_length: usize) -> Option<(Vec<TerminalCharacter>, usize)> {
        self.help_text_version(max_length, HintTier::Full)
    }

    fn help_text_version_medium(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        self.help_text_version(max_length, HintTier::Medium)
    }

    fn help_text_version_short(
        &self,
        max_length: usize,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        self.help_text_version(max_length, HintTier::Minimal)
    }

    fn help_text_version(
        &self,
        max_length: usize,
        tier: HintTier,
    ) -> Option<(Vec<TerminalCharacter>, usize)> {
        let segments = resize_segments(self.is_floating, self.mouse_scroll_resize, tier);
        let (characters, length) = self.render_hint_segments(&segments);
        (length <= max_length).then_some((characters, length))
    }

    fn render_held_undertitle(&self) -> Result<Vec<TerminalCharacter>> {
        let max_undertitle_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let (mut first_part, first_part_len) = self.first_exited_held_title_part_full(false);
        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_RIGHT), self.color);
        let res = if self.is_main_client {
            let (mut second_part, second_part_len) = self.second_held_title_part_full();
            let full_text_len = first_part_len + second_part_len;
            if full_text_len <= max_undertitle_length {
                // render exit status and tips
                let mut padding = String::new();
                for col in full_text_len..max_undertitle_length {
                    padding.push_str(self.horizontal(self.geom.x + 1 + col));
                }
                let mut ret = vec![];
                ret.append(&mut left_boundary);
                ret.append(&mut first_part);
                ret.append(&mut second_part);
                ret.append(&mut foreground_color(&padding, self.color));
                ret.append(&mut right_boundary);
                ret
            } else if first_part_len <= max_undertitle_length {
                // render only exit status
                let mut padding = String::new();
                for col in first_part_len..max_undertitle_length {
                    padding.push_str(self.horizontal(self.geom.x + 1 + col));
                }
                let mut ret = vec![];
                ret.append(&mut left_boundary);
                ret.append(&mut first_part);
                ret.append(&mut foreground_color(&padding, self.color));
                ret.append(&mut right_boundary);
                ret
            } else {
                self.empty_undertitle(max_undertitle_length)
            }
        } else {
            if first_part_len <= max_undertitle_length {
                // render first part
                let full_text_len = first_part_len;
                let mut padding = String::new();
                for col in full_text_len..max_undertitle_length {
                    padding.push_str(self.horizontal(self.geom.x + 1 + col));
                }
                let mut ret = vec![];
                ret.append(&mut left_boundary);
                ret.append(&mut first_part);
                ret.append(&mut foreground_color(&padding, self.color));
                ret.append(&mut right_boundary);
                ret
            } else {
                self.empty_undertitle(max_undertitle_length)
            }
        };
        Ok(res)
    }
    /// The bottom frame line of a pane whose root process is stopped.
    ///
    /// Degrades by tier rather than by dropping halves the way the held
    /// undertitle does: the marker on its own says the pane is stuck without
    /// saying what to do about it, so the key is the last thing to go — and only
    /// for a client that could not act on it anyway.
    fn render_suspended_undertitle(&self) -> Result<Vec<TerminalCharacter>> {
        let max_undertitle_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_RIGHT), self.color);
        let mut rendered = None;
        if self.is_main_client {
            for tier in [HintTier::Full, HintTier::Medium, HintTier::Minimal] {
                let (characters, len) = self.render_hint_segments(&suspended_segments(tier));
                if len <= max_undertitle_length {
                    rendered = Some((characters, len));
                    break;
                }
            }
        }
        if rendered.is_none() {
            let (characters, len) = self.render_hint_segments(&suspended_marker_segments());
            if len <= max_undertitle_length {
                rendered = Some((characters, len));
            }
        }
        let Some((mut characters, len)) = rendered else {
            return Ok(self.empty_undertitle(max_undertitle_length));
        };
        let mut padding = String::new();
        for col in len..max_undertitle_length {
            padding.push_str(self.horizontal(self.geom.x + 1 + col));
        }
        let mut ret = vec![];
        ret.append(&mut left_boundary);
        ret.append(&mut characters);
        ret.append(&mut foreground_color(&padding, self.color));
        ret.append(&mut right_boundary);
        Ok(ret)
    }
    fn render_mouse_shortcuts_undertitle(&self) -> Result<Vec<TerminalCharacter>> {
        let max_undertitle_length = self.geom.cols.saturating_sub(2); // 2 for the left and right corners
        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_RIGHT), self.color);
        let res = if self.is_main_client {
            self.empty_undertitle(max_undertitle_length)
        } else {
            let (mut hover_shortcuts, hover_shortcuts_len) = self.hover_shortcuts_part_full();
            if hover_shortcuts_len <= max_undertitle_length {
                // render exit status and tips
                let mut padding = String::new();
                for col in hover_shortcuts_len..max_undertitle_length {
                    padding.push_str(self.horizontal(self.geom.x + 1 + col));
                }
                let mut ret = vec![];
                ret.append(&mut left_boundary);
                ret.append(&mut hover_shortcuts);
                ret.append(&mut foreground_color(&padding, self.color));
                ret.append(&mut right_boundary);
                ret
            } else {
                self.empty_undertitle(max_undertitle_length)
            }
        };
        Ok(res)
    }
    pub fn clicked_on_pinned(&mut self, position: Position) -> bool {
        if !self.is_floating
            || !self.is_selectable
            || !self.show_pinned_indication
            || !self.should_draw_pane_frames
            || self.omit_title
            || self.stack_list_entry.is_some()
            || position.line()
                != -(self.content_offset.top as isize) - isize::from(self.subtitle.is_some())
        {
            return false;
        }
        let column = position.column() + self.content_offset.left;
        match self.title_cells(self.geom.cols.saturating_sub(2)) {
            Some(width) => {
                let Some(density) = self.title_density else {
                    return false;
                };
                // A normal cell can touch two title cells. Either counts as clicked.
                let Some(inside) = column.checked_sub(1) else {
                    return false;
                };
                let (start, end) = density.columns(inside, inside + 1);
                self.in_title_cells(width + 2)
                    .pin_columns()
                    .is_some_and(|pin| pin.start < end + 1 && start + 1 < pin.end)
            },
            None => self.pin_columns().is_some_and(|pin| pin.contains(&column)),
        }
    }
    /// The columns of the pin checkbox, from the frame's left corner.
    fn pin_columns(&self) -> Option<std::ops::Range<usize>> {
        // Match the space assigned to the right side by the title layout. A title
        // that consumes it all has no pin control to click.
        let total_title_length = self.geom.cols.saturating_sub(2);
        let right_side_space = match self.render_title_middle(total_title_length) {
            Some((_, middle_length)) => {
                let side_space = total_title_length.saturating_sub(middle_length + 2) / 2;
                if side_space == 0 && self.agent_title.marker().is_some() {
                    self.render_title_left_side(total_title_length)
                        .map(|(_, length)| total_title_length.saturating_sub(length + 1))
                } else {
                    self.render_title_left_side(side_space).map(|_| side_space)
                }
            },
            None => self
                .render_title_left_side(total_title_length)
                .map(|(_, length)| total_title_length.saturating_sub(length + 1)),
        };
        self.render_pinned_indication(right_side_space?)?;
        // The checkbox is followed by one space and the right border.
        let start = self.geom.cols.checked_sub(5)?;
        Some(start..start + 3)
    }
    pub fn render(&self) -> Result<(Vec<CharacterChunk>, Option<String>)> {
        let (mut chunks, output) = self
            .render_frame()
            .context("failed to render themed pane frame")?;
        for chunk in &mut chunks {
            self.add_chrome_colors(chunk);
        }
        Ok((chunks, output))
    }

    /// The title line of a frame without borders, or with no room for them.
    fn one_line_title(&self) -> Result<Vec<TerminalCharacter>> {
        let mut title = self.render_one_line_title()?;
        for _ in 0..self.columns_kept_for_divider() {
            title.pop();
        }
        self.fill_titlebar(&mut title);
        Ok(title)
    }
    /// The title is offset to the right to give room to the boundary drawn between the panes.
    fn columns_kept_for_divider(&self) -> usize {
        usize::from(self.content_offset.right != 0 && !self.should_draw_pane_frames)
    }
    fn one_line_title_y(&self) -> usize {
        if self.pane_is_stacked_under && !self.should_draw_pane_frames {
            // we only want to use the bottom offset in this case because panes that are
            // stacked above the flexible pane should actually appear exactly where they are on
            // screen, the content offset being "absorbed" by the flexible pane below them
            self.geom.y.saturating_sub(self.content_offset.bottom)
        } else {
            self.geom.y
        }
    }
    fn subtitle_columns(&self) -> usize {
        self.geom
            .cols
            .saturating_sub(self.content_offset.left + self.content_offset.right)
    }
    fn subtitle_line(&self, subtitle: &str, width: usize) -> Vec<TerminalCharacter> {
        let mut characters = dimmed_foreground_color(subtitle, self.color);
        let mut used: usize = characters.iter().map(|c| c.width()).sum();
        if used > width {
            used = 0;
            characters = characters
                .into_iter()
                .take_while(|c| {
                    if used + c.width() > width.saturating_sub(1) {
                        return false;
                    }
                    used += c.width();
                    true
                })
                .collect();
            if width > 0 {
                characters.extend(dimmed_foreground_color("…", self.color));
                used += 1;
            }
        }
        characters.extend(std::iter::repeat_n(
            EMPTY_TERMINAL_CHARACTER,
            width.saturating_sub(used),
        ));
        characters
    }
    /// Whether the title is in a border, between two corners.
    fn title_is_in_border(&self) -> bool {
        self.stack_list_entry.is_none() && self.should_draw_pane_frames
    }
    /// How many whole title cells `cols` normal ones have space for, if a row of them has any.
    fn title_cells(&self, cols: usize) -> Option<usize> {
        let (whole, _) = self
            .title_density?
            .title_columns(u16::try_from(cols).ok()?)?;
        Some(whole.into())
    }
    /// This frame as wide as `cols` title cells.
    fn in_title_cells(&self, cols: usize) -> Self {
        let mut frame = self.clone();
        frame.geom.cols = cols;
        frame.in_title_cells = true;
        frame
    }
    /// The title and the subtitle laid out in the window's title cells. Borders stay out of them:
    /// a title in one goes from corner to corner.
    pub fn scaled_titles(&self) -> &[ScaledTitle] {
        self.scaled_titles.0.get_or_init(|| {
            if self.omit_title || self.title_density.is_none() {
                return Vec::new();
            }
            let mut titles = Vec::new();
            match self.scaled_title() {
                Ok(title) => titles.extend(title),
                Err(error) => Err::<(), _>(error)
                    .context("failed to lay out a scaled pane title")
                    .non_fatal(),
            }
            if let Some((subtitle, y)) = &self.subtitle
                && self.stack_list_entry.is_none()
                && let cols = self.subtitle_columns()
                && let Some(width) = self.title_cells(cols)
            {
                let line = self.subtitle_line(subtitle, width);
                let x = self.geom.x + self.content_offset.left;
                titles.extend(self.scaled_row(x, *y, cols, line, EMPTY_TERMINAL_CHARACTER));
            }
            titles
        })
    }
    fn scaled_title(&self) -> Result<Option<ScaledTitle>> {
        let (x, y, cols) = if self.title_is_in_border() {
            (
                self.geom.x + 1,
                self.geom.y,
                self.geom.cols.saturating_sub(2),
            )
        } else if self.stack_list_entry.is_some() {
            (self.geom.x, self.geom.y, self.geom.cols)
        } else {
            let kept = self.columns_kept_for_divider();
            (
                self.geom.x,
                self.one_line_title_y(),
                self.geom.cols.saturating_sub(kept),
            )
        };
        let Some(width) = self.title_cells(cols) else {
            return Ok(None);
        };
        let line = if let Some(entry) = &self.stack_list_entry {
            let frame = self.in_title_cells(width);
            let mut line = frame.render_stack_list_entry(entry);
            frame.fill_titlebar(&mut line);
            line
        } else if self.title_is_in_border() {
            let mut line = self.in_title_cells(width + 2).render_title()?;
            // The corners, which are borders.
            line.pop();
            if !line.is_empty() {
                line.remove(0);
            }
            if self.geom.rows == 1 {
                self.fill_titlebar(&mut line);
            }
            line
        } else {
            self.in_title_cells(width + self.columns_kept_for_divider())
                .one_line_title()?
        };
        // A border goes on up to the corner, and a title bar's colours up to its edge.
        let in_border = self.title_is_in_border();
        let filler = match line.last() {
            Some(last) if in_border => last.clone(),
            Some(last) => TerminalCharacter::new_styled(' ', last.styles.clone()),
            None => EMPTY_TERMINAL_CHARACTER,
        };
        Ok(self.scaled_row(x, y, cols, line, filler))
    }
    fn scaled_row(
        &self,
        x: usize,
        y: usize,
        cols: usize,
        mut line: Vec<TerminalCharacter>,
        filler: TerminalCharacter,
    ) -> Option<ScaledTitle> {
        let (whole, width) = self
            .title_density?
            .title_columns(u16::try_from(cols).ok()?)?;
        if width > whole {
            line.push(filler);
        }
        let mut chunk = CharacterChunk::new(line, 0, 0);
        self.add_chrome_colors(&mut chunk);
        Some(ScaledTitle {
            x,
            y,
            cols,
            width: width.into(),
            chunk,
        })
    }
    fn add_chrome_colors(&self, chunk: &mut CharacterChunk) {
        if let Some((foreground, background)) = self.style.chrome_colors() {
            chunk.add_pane_defaults(Some(foreground.into()), Some(background.into()));
        }
    }

    fn render_frame(&self) -> Result<(Vec<CharacterChunk>, Option<String>)> {
        let err_context = || "failed to render pane frame";
        let mut character_chunks = vec![];
        if self.omit_title {
            return Ok((character_chunks, None));
        }
        if let Some(entry) = &self.stack_list_entry {
            let mut characters = self.render_stack_list_entry(entry);
            self.fill_titlebar(&mut characters);
            character_chunks.push(CharacterChunk::new(characters, self.geom.x, self.geom.y));
            return Ok((character_chunks, None));
        }
        if self.geom.rows == 1 || !self.should_draw_pane_frames {
            // we do this explicitly when not drawing pane frames because this should only happen
            // if this is a stacked pane with pane frames off (and it doesn't necessarily have only
            // 1 row because it could also be a flexible stacked pane)
            // in this case we should always draw the pane title line, and only the title line
            let one_line_title = self.one_line_title().with_context(err_context)?;
            let y_coords_of_title = self.one_line_title_y();

            character_chunks.push(CharacterChunk::new(
                one_line_title,
                self.geom.x,
                y_coords_of_title,
            ));
        } else {
            for row in 0..self.geom.rows {
                if row == 0 {
                    // top row
                    let title = self.render_title().with_context(err_context)?;
                    let x = self.geom.x;
                    let y = self.geom.y + row;
                    character_chunks.push(CharacterChunk::new(title, x, y));
                } else if row == self.geom.rows - 1 {
                    // bottom row
                    if self.highlight_tooltip.is_some() && self.is_main_client {
                        let x = self.geom.x;
                        let y = self.geom.y + row;
                        character_chunks.push(CharacterChunk::new(
                            self.render_highlight_tooltip_undertitle()
                                .with_context(err_context)?,
                            x,
                            y,
                        ));
                    } else if self.show_help_text && self.is_main_client {
                        let x = self.geom.x;
                        let y = self.geom.y + row;
                        character_chunks.push(CharacterChunk::new(
                            self.render_help_text_undertitle()
                                .with_context(err_context)?,
                            x,
                            y,
                        ));
                    } else if self.mouse_is_hovering_over_pane && !self.is_main_client {
                        let x = self.geom.x;
                        let y = self.geom.y + row;
                        character_chunks.push(CharacterChunk::new(
                            self.render_mouse_shortcuts_undertitle()
                                .with_context(err_context)?,
                            x,
                            y,
                        ));
                    } else if self.is_suspended {
                        let x = self.geom.x;
                        let y = self.geom.y + row;
                        character_chunks.push(CharacterChunk::new(
                            self.render_suspended_undertitle()
                                .with_context(err_context)?,
                            x,
                            y,
                        ));
                    } else if self.exit_status.is_some() || self.is_first_run {
                        let x = self.geom.x;
                        let y = self.geom.y + row;
                        character_chunks.push(CharacterChunk::new(
                            self.render_held_undertitle().with_context(err_context)?,
                            x,
                            y,
                        ));
                    } else {
                        let mut bottom_row = vec![];
                        for col in 0..self.geom.cols {
                            let boundary = if col == 0 {
                                // bottom left corner
                                self.get_corner(boundary_type::BOTTOM_LEFT)
                            } else if col == self.geom.cols - 1 {
                                // bottom right corner
                                self.get_corner(boundary_type::BOTTOM_RIGHT)
                            } else {
                                self.horizontal(self.geom.x + col)
                            };

                            let mut boundary_character = foreground_color(boundary, self.color);
                            bottom_row.append(&mut boundary_character);
                        }
                        let x = self.geom.x;
                        let y = self.geom.y + row;
                        character_chunks.push(CharacterChunk::new(bottom_row, x, y));
                    }
                } else {
                    let boundary_character_left =
                        foreground_color(boundary_type::VERTICAL, self.color);
                    let boundary_character_right =
                        foreground_color(boundary_type::VERTICAL, self.color);

                    let x = self.geom.x;
                    let y = self.geom.y + row;
                    character_chunks.push(CharacterChunk::new(boundary_character_left, x, y));

                    let x = (self.geom.x + self.geom.cols).saturating_sub(1);
                    let y = self.geom.y + row;
                    character_chunks.push(CharacterChunk::new(boundary_character_right, x, y));
                }
            }
        }
        if let Some((subtitle, y)) = &self.subtitle {
            let characters = self.subtitle_line(subtitle, self.subtitle_columns());
            character_chunks.push(CharacterChunk::new(
                characters,
                self.geom.x + self.content_offset.left,
                *y,
            ));
        }
        Ok((character_chunks, None))
    }
    fn render_hint_segments(&self, segments: &[HintSegment]) -> (Vec<TerminalCharacter>, usize) {
        self.render_hint_segments_in_context(segments, false)
    }
    fn render_hint_segments_in_context(
        &self,
        segments: &[HintSegment],
        inline: bool,
    ) -> (Vec<TerminalCharacter>, usize) {
        let mut characters = vec![];
        let mut length = 0;
        for segment in segments {
            let color = match segment.level {
                HintLevel::Plain => self.color,
                HintLevel::Emphasis => Some(self.style.colors.text_unselected.emphasis_0),
                HintLevel::Emphasis2 => Some(self.style.colors.text_unselected.emphasis_2),
                HintLevel::Error => Some(self.style.colors.exit_code_error.base),
                HintLevel::Success => Some(self.style.colors.exit_code_success.base),
            };
            let color = if inline && self.titles_style {
                let colors = self.title_colors();
                match segment.level {
                    HintLevel::Plain => Some(colors.base),
                    _ => {
                        color.map(|color| ribbon_foreground(color, colors.base, colors.background))
                    },
                }
            } else {
                color
            };
            characters.append(&mut foreground_color(&segment.text, color));
            length += segment.text.width();
        }
        (characters, length)
    }
    fn first_exited_held_title_part_full(&self, inline: bool) -> (Vec<TerminalCharacter>, usize) {
        match self.exit_status {
            Some(ExitStatus::Code(exit_code)) => self.render_hint_segments_in_context(
                &exit_code_segments(HintExitStatus::Code(exit_code)),
                inline,
            ),
            Some(ExitStatus::Exited) => self.render_hint_segments_in_context(
                &exit_code_segments(HintExitStatus::Exited),
                inline,
            ),
            None => (foreground_color(boundary_type::HORIZONTAL, self.color), 1),
        }
    }
    fn second_held_title_part_full(&self) -> (Vec<TerminalCharacter>, usize) {
        self.render_hint_segments(&rerun_segments(self.is_first_run, HintTier::Full))
    }
    fn hover_shortcuts_part_full(&self) -> (Vec<TerminalCharacter>, usize) {
        self.render_hint_segments(&hover_segments(HintTier::Full))
    }
    fn empty_undertitle(&self, max_undertitle_length: usize) -> Vec<TerminalCharacter> {
        let mut left_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_LEFT), self.color);
        let mut right_boundary =
            foreground_color(self.get_corner(boundary_type::BOTTOM_RIGHT), self.color);
        let mut ret = vec![];
        let mut padding = String::new();
        for col in 0..max_undertitle_length {
            padding.push_str(self.horizontal(self.geom.x + 1 + col));
        }
        ret.append(&mut left_boundary);
        ret.append(&mut foreground_color(&padding, self.color));
        ret.append(&mut right_boundary);
        ret
    }
}

#[cfg(test)]
#[path = "unit/pane_boundaries_frame_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/frame_background_tests.rs"]
mod frame_background_tests;
