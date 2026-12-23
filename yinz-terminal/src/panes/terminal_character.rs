use std::convert::From;
use std::fmt::{self, Debug, Display, Formatter};
use std::ops::{Index, IndexMut};
use std::rc::Rc;
use unicode_width::UnicodeWidthChar;

use unicode_width::UnicodeWidthStr;
use vte::ParamsIter;
use yinz_types::data::PaletteColor;
use yinz_types::input::command::RunCommand;
use yinz_types::structured_render::ButtonCell;
use yinz_types::style::Style;
use yinz_types::style::StyleDeclaration;

use crate::panes::alacritty_functions::parse_sgr_color;
use crate::panes::cluster_table;

pub const EMPTY_TERMINAL_CHARACTER: TerminalCharacter = TerminalCharacter {
    character: ' ',
    packed: 1,
    styles: RcCharacterStyles::Reset,
};

/// The most code points one cell keeps: its `character` plus 31 attached ones. Later marks
/// are dropped.
pub const MAX_CODE_POINTS_PER_CELL: usize = 32;
const WIDTH_MASK: u32 = 0x7f;
const EXPLICIT_BIT: u32 = 0x80;
const EXTRA_SHIFT: u32 = 8;
const EXTRA_TAG: u32 = 1 << 23;
const EXTRA_VALUE_MASK: u32 = EXTRA_TAG - 1;
/// The widest cell the packed width field holds. Real widths are 0..=2.
pub const MAX_CELL_WIDTH: usize = WIDTH_MASK as usize;

/// Whether the grid attaches `c` to the cell before it instead of giving it a cell: zero width
/// and from U+0300 on (combining marks, joiners, variation selectors), or the soft hyphen.
/// Kitty placeholder diacritics match too; the grid records those as image coordinates first.
#[inline]
pub fn attaches_to_preceding_cell(c: char) -> bool {
    ((c as u32) >= 0x300 || c == '\u{AD}') && c.width().unwrap_or(0) == 0
}

pub const RESET_STYLES: CharacterStyles = CharacterStyles {
    foreground: Some(AnsiCode::Reset),
    background: Some(AnsiCode::Reset),
    underline_color: Some(AnsiCode::Reset),
    strike: Some(AnsiCode::Reset),
    hidden: Some(AnsiCode::Reset),
    reverse: Some(AnsiCode::Reset),
    slow_blink: Some(AnsiCode::Reset),
    fast_blink: Some(AnsiCode::Reset),
    underline: Some(AnsiCode::Reset),
    bold: Some(AnsiCode::Reset),
    dim: Some(AnsiCode::Reset),
    italic: Some(AnsiCode::Reset),
    link_anchor: Some(LinkAnchor::End),
    button: None,
    styled_underlines_enabled: false,
};

// Prefer to use RcCharacterStyles::default() where it makes sense
// as it will reduce memory usage
pub const DEFAULT_STYLES: CharacterStyles = CharacterStyles {
    foreground: None,
    background: None,
    underline_color: None,
    strike: None,
    hidden: None,
    reverse: None,
    slow_blink: None,
    fast_blink: None,
    underline: None,
    bold: None,
    dim: None,
    italic: None,
    link_anchor: None,
    button: None,
    styled_underlines_enabled: false,
};

thread_local! {
    static RC_DEFAULT_STYLES: RcCharacterStyles =
        RcCharacterStyles::Rc(Rc::new(DEFAULT_STYLES));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AnsiCode {
    On,
    Reset,
    NamedColor(NamedColor),
    RgbCode((u8, u8, u8)),
    ColorIndex(u8),
    Underline(Option<AnsiStyledUnderline>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum AnsiStyledUnderline {
    Double,
    Undercurl,
    Underdotted,
    Underdashed,
}

impl From<PaletteColor> for AnsiCode {
    fn from(palette_color: PaletteColor) -> Self {
        match palette_color {
            PaletteColor::Rgb((r, g, b)) => AnsiCode::RgbCode((r, g, b)),
            PaletteColor::EightBit(index) => AnsiCode::ColorIndex(index),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Debug, serde::Serialize, serde::Deserialize)]
pub enum NamedColor {
    Black,
    Red,
    Green,
    Yellow,
    Blue,
    Magenta,
    Cyan,
    White,
    BrightBlack,
    BrightRed,
    BrightGreen,
    BrightYellow,
    BrightBlue,
    BrightMagenta,
    BrightCyan,
    BrightWhite,
}

impl NamedColor {
    fn to_foreground_ansi_code(self) -> String {
        let v = match self {
            NamedColor::Black => 30,
            NamedColor::Red => 31,
            NamedColor::Green => 32,
            NamedColor::Yellow => 33,
            NamedColor::Blue => 34,
            NamedColor::Magenta => 35,
            NamedColor::Cyan => 36,
            NamedColor::White => 37,
            NamedColor::BrightBlack => 90,
            NamedColor::BrightRed => 91,
            NamedColor::BrightGreen => 92,
            NamedColor::BrightYellow => 93,
            NamedColor::BrightBlue => 94,
            NamedColor::BrightMagenta => 95,
            NamedColor::BrightCyan => 96,
            NamedColor::BrightWhite => 97,
        };

        v.to_string()
    }
    fn to_background_ansi_code(self) -> String {
        let v = match self {
            NamedColor::Black => 40,
            NamedColor::Red => 41,
            NamedColor::Green => 42,
            NamedColor::Yellow => 43,
            NamedColor::Blue => 44,
            NamedColor::Magenta => 45,
            NamedColor::Cyan => 46,
            NamedColor::White => 47,
            NamedColor::BrightBlack => 100,
            NamedColor::BrightRed => 101,
            NamedColor::BrightGreen => 102,
            NamedColor::BrightYellow => 103,
            NamedColor::BrightBlue => 104,
            NamedColor::BrightMagenta => 105,
            NamedColor::BrightCyan => 106,
            NamedColor::BrightWhite => 107,
        };

        v.to_string()
    }
}

// This enum carefully only has two variants so
// enum niche optimisations can keep it at the same byte size as pointers
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum RcCharacterStyles {
    Reset,
    Rc(Rc<CharacterStyles>),
}

#[cfg(target_arch = "x86_64")]
const _: [(); 8] = [(); std::mem::size_of::<RcCharacterStyles>()];

impl From<CharacterStyles> for RcCharacterStyles {
    fn from(styles: CharacterStyles) -> Self {
        if styles == RESET_STYLES {
            RcCharacterStyles::Reset
        } else {
            RcCharacterStyles::Rc(Rc::new(styles))
        }
    }
}

impl Default for RcCharacterStyles {
    fn default() -> Self {
        RC_DEFAULT_STYLES.with(|s| s.clone())
    }
}

impl std::ops::Deref for RcCharacterStyles {
    type Target = CharacterStyles;

    fn deref(&self) -> &Self::Target {
        match self {
            RcCharacterStyles::Reset => &RESET_STYLES,
            RcCharacterStyles::Rc(styles) => styles,
        }
    }
}

impl Display for RcCharacterStyles {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let styles: &CharacterStyles = self;
        Display::fmt(&styles, f)
    }
}

impl RcCharacterStyles {
    pub fn reset() -> Self {
        Self::Reset
    }

    /// Whether both are the same allocation, and so certainly equal. Consecutive cells
    /// printed with one pen share their styles this way.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Reset, Self::Reset) => true,
            (Self::Rc(a), Self::Rc(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn update(&mut self, f: impl FnOnce(&mut CharacterStyles)) {
        let mut styles: CharacterStyles = **self;
        f(&mut styles);
        *self = styles.into();
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct CharacterStyles {
    pub foreground: Option<AnsiCode>,
    pub background: Option<AnsiCode>,
    pub underline_color: Option<AnsiCode>,
    pub strike: Option<AnsiCode>,
    pub hidden: Option<AnsiCode>,
    pub reverse: Option<AnsiCode>,
    pub slow_blink: Option<AnsiCode>,
    pub fast_blink: Option<AnsiCode>,
    pub underline: Option<AnsiCode>,
    pub bold: Option<AnsiCode>,
    pub dim: Option<AnsiCode>,
    pub italic: Option<AnsiCode>,
    pub link_anchor: Option<LinkAnchor>,
    /// The button this character is part of. Only native windows show it.
    #[serde(default)]
    pub button: Option<ButtonCell>,
    pub styled_underlines_enabled: bool,
}

impl PartialEq for CharacterStyles {
    fn eq(&self, other: &Self) -> bool {
        self.foreground == other.foreground
            && self.background == other.background
            && self.underline_color == other.underline_color
            && self.strike == other.strike
            && self.hidden == other.hidden
            && self.reverse == other.reverse
            && self.slow_blink == other.slow_blink
            && self.fast_blink == other.fast_blink
            && self.underline == other.underline
            && self.bold == other.bold
            && self.dim == other.dim
            && self.italic == other.italic
            && self.link_anchor == other.link_anchor
            && self.button == other.button
    }
}

impl CharacterStyles {
    pub fn foreground(mut self, foreground_code: Option<AnsiCode>) -> Self {
        self.foreground = foreground_code;
        self
    }
    pub fn background(mut self, background_code: Option<AnsiCode>) -> Self {
        self.background = background_code;
        self
    }
    pub fn underline_color(mut self, underline_color_code: Option<AnsiCode>) -> Self {
        self.underline_color = underline_color_code;
        self
    }
    pub fn bold(mut self, bold_code: Option<AnsiCode>) -> Self {
        self.bold = bold_code;
        self
    }
    pub fn dim(mut self, dim_code: Option<AnsiCode>) -> Self {
        self.dim = dim_code;
        self
    }
    pub fn italic(mut self, italic_code: Option<AnsiCode>) -> Self {
        self.italic = italic_code;
        self
    }
    pub fn underline(mut self, underline_code: Option<AnsiCode>) -> Self {
        self.underline = underline_code;
        self
    }
    pub fn blink_slow(mut self, slow_blink_code: Option<AnsiCode>) -> Self {
        self.slow_blink = slow_blink_code;
        self
    }
    pub fn blink_fast(mut self, fast_blink_code: Option<AnsiCode>) -> Self {
        self.fast_blink = fast_blink_code;
        self
    }
    pub fn reverse(mut self, reverse_code: Option<AnsiCode>) -> Self {
        self.reverse = reverse_code;
        self
    }
    pub fn hidden(mut self, hidden_code: Option<AnsiCode>) -> Self {
        self.hidden = hidden_code;
        self
    }
    pub fn strike(mut self, strike_code: Option<AnsiCode>) -> Self {
        self.strike = strike_code;
        self
    }
    pub fn link_anchor(mut self, link_anchor: Option<LinkAnchor>) -> Self {
        self.link_anchor = link_anchor;
        self
    }
    pub fn enable_styled_underlines(mut self, enabled: bool) -> Self {
        self.styled_underlines_enabled = enabled;
        self
    }
    pub fn clear(&mut self) {
        self.foreground = None;
        self.background = None;
        self.underline_color = None;
        self.strike = None;
        self.hidden = None;
        self.reverse = None;
        self.slow_blink = None;
        self.fast_blink = None;
        self.underline = None;
        self.bold = None;
        self.dim = None;
        self.italic = None;
        self.link_anchor = None;
        self.button = None;
    }
    pub fn update_and_return_diff(
        &mut self,
        new_styles: &CharacterStyles,
        changed_colors: Option<[Option<AnsiCode>; 256]>,
    ) -> Option<CharacterStyles> {
        // `changed_colors` only remaps the colors in a diff, and an unchanged style
        // has no diff to remap.
        if self == new_styles {
            return None;
        }

        if *new_styles == RESET_STYLES {
            *self = RESET_STYLES.enable_styled_underlines(self.styled_underlines_enabled);
            return Some(RESET_STYLES.enable_styled_underlines(self.styled_underlines_enabled));
        }

        // create diff from all changed styles
        let mut diff = DEFAULT_STYLES.enable_styled_underlines(self.styled_underlines_enabled);

        if self.foreground != new_styles.foreground {
            diff.foreground = new_styles.foreground;
        }
        if self.background != new_styles.background {
            diff.background = new_styles.background;
        }
        if self.underline_color != new_styles.underline_color {
            diff.underline_color = new_styles.underline_color;
        }
        if self.strike != new_styles.strike {
            diff.strike = new_styles.strike;
        }
        if self.hidden != new_styles.hidden {
            diff.hidden = new_styles.hidden;
        }
        if self.reverse != new_styles.reverse {
            diff.reverse = new_styles.reverse;
        }
        if self.slow_blink != new_styles.slow_blink {
            diff.slow_blink = new_styles.slow_blink;
        }
        if self.fast_blink != new_styles.fast_blink {
            diff.fast_blink = new_styles.fast_blink;
        }
        if self.underline != new_styles.underline {
            diff.underline = new_styles.underline;
        }
        if self.bold != new_styles.bold {
            diff.bold = new_styles.bold;
        }
        if self.dim != new_styles.dim {
            diff.dim = new_styles.dim;
        }
        // SGR 22 resets both bold and dim, so reapply either attribute that stays enabled.
        if diff.bold == Some(AnsiCode::Reset) && new_styles.dim == Some(AnsiCode::On) {
            diff.dim = new_styles.dim;
        }
        if diff.dim == Some(AnsiCode::Reset) && new_styles.bold == Some(AnsiCode::On) {
            diff.bold = new_styles.bold;
        }
        if self.italic != new_styles.italic {
            diff.italic = new_styles.italic;
        }
        if self.link_anchor != new_styles.link_anchor {
            // A cell without a link ends the one before it, whether or not it says so.
            diff.link_anchor = match (self.link_anchor, new_styles.link_anchor) {
                (Some(LinkAnchor::Start(_)), None) => Some(LinkAnchor::End),
                (_, link_anchor) => link_anchor,
            };
        }

        // apply new styles
        *self = new_styles.enable_styled_underlines(self.styled_underlines_enabled);

        if let Some(changed_colors) = changed_colors {
            for color in [
                &mut diff.foreground,
                &mut diff.background,
                &mut diff.underline_color,
            ] {
                let index = match *color {
                    Some(AnsiCode::ColorIndex(index)) => index,
                    Some(AnsiCode::NamedColor(named)) => named as u8,
                    _ => continue,
                };
                if let Some(changed_color) = changed_colors[index as usize] {
                    *color = Some(changed_color);
                }
            }
        }
        Some(diff)
    }
    fn reset_ansi(&mut self) {
        self.foreground = Some(AnsiCode::Reset);
        self.background = Some(AnsiCode::Reset);
        self.underline_color = Some(AnsiCode::Reset);
        self.bold = Some(AnsiCode::Reset);
        self.dim = Some(AnsiCode::Reset);
        self.italic = Some(AnsiCode::Reset);
        self.underline = Some(AnsiCode::Reset);
        self.slow_blink = Some(AnsiCode::Reset);
        self.fast_blink = Some(AnsiCode::Reset);
        self.reverse = Some(AnsiCode::Reset);
        self.hidden = Some(AnsiCode::Reset);
        self.strike = Some(AnsiCode::Reset);
        // Deliberately don't end link anchor or button
    }
    pub fn add_style_from_ansi_params(&mut self, params: &mut ParamsIter) {
        while let Some(param) = params.next() {
            match param {
                [] | [0] => self.reset_ansi(),
                [1] => *self = self.bold(Some(AnsiCode::On)),
                [2] => *self = self.dim(Some(AnsiCode::On)),
                [3] => *self = self.italic(Some(AnsiCode::On)),
                [4, 0] => *self = self.underline(Some(AnsiCode::Reset)),
                [4, 1] => *self = self.underline(Some(AnsiCode::Underline(None))),
                [4, 2] => {
                    *self =
                        self.underline(Some(AnsiCode::Underline(Some(AnsiStyledUnderline::Double))))
                },
                [4, 3] => {
                    *self = self.underline(Some(AnsiCode::Underline(Some(
                        AnsiStyledUnderline::Undercurl,
                    ))))
                },
                [4, 4] => {
                    *self = self.underline(Some(AnsiCode::Underline(Some(
                        AnsiStyledUnderline::Underdotted,
                    ))))
                },
                [4, 5] => {
                    *self = self.underline(Some(AnsiCode::Underline(Some(
                        AnsiStyledUnderline::Underdashed,
                    ))))
                },
                [4] => *self = self.underline(Some(AnsiCode::Underline(None))),
                [5] => *self = self.blink_slow(Some(AnsiCode::On)),
                [6] => *self = self.blink_fast(Some(AnsiCode::On)),
                [7] => *self = self.reverse(Some(AnsiCode::On)),
                [8] => *self = self.hidden(Some(AnsiCode::On)),
                [9] => *self = self.strike(Some(AnsiCode::On)),
                [21] => *self = self.bold(Some(AnsiCode::Reset)),
                [22] => {
                    *self = self.bold(Some(AnsiCode::Reset));
                    *self = self.dim(Some(AnsiCode::Reset));
                },
                [23] => *self = self.italic(Some(AnsiCode::Reset)),
                [24] => *self = self.underline(Some(AnsiCode::Reset)),
                [25] => {
                    *self = self.blink_slow(Some(AnsiCode::Reset));
                    *self = self.blink_fast(Some(AnsiCode::Reset));
                },
                [27] => *self = self.reverse(Some(AnsiCode::Reset)),
                [28] => *self = self.hidden(Some(AnsiCode::Reset)),
                [29] => *self = self.strike(Some(AnsiCode::Reset)),
                [30] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::Black))),
                [31] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::Red))),
                [32] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::Green))),
                [33] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::Yellow))),
                [34] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::Blue))),
                [35] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::Magenta))),
                [36] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::Cyan))),
                [37] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::White))),
                [38] => {
                    let mut iter = params.map(|param| param[0]);
                    if let Some(ansi_code) = parse_sgr_color(&mut iter) {
                        *self = self.foreground(Some(ansi_code));
                    }
                },
                [38, params @ ..] => {
                    let rgb_start = if params.len() > 4 { 2 } else { 1 };
                    let rgb_iter = params[rgb_start..].iter().copied();
                    let mut iter = std::iter::once(params[0]).chain(rgb_iter);
                    if let Some(ansi_code) = parse_sgr_color(&mut iter) {
                        *self = self.foreground(Some(ansi_code));
                    }
                },
                [39] => *self = self.foreground(Some(AnsiCode::Reset)),
                [40] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::Black))),
                [41] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::Red))),
                [42] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::Green))),
                [43] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::Yellow))),
                [44] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::Blue))),
                [45] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::Magenta))),
                [46] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::Cyan))),
                [47] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::White))),
                [48] => {
                    let mut iter = params.map(|param| param[0]);
                    if let Some(ansi_code) = parse_sgr_color(&mut iter) {
                        *self = self.background(Some(ansi_code));
                    }
                },
                [48, params @ ..] => {
                    let rgb_start = if params.len() > 4 { 2 } else { 1 };
                    let rgb_iter = params[rgb_start..].iter().copied();
                    let mut iter = std::iter::once(params[0]).chain(rgb_iter);
                    if let Some(ansi_code) = parse_sgr_color(&mut iter) {
                        *self = self.background(Some(ansi_code));
                    }
                },
                [49] => *self = self.background(Some(AnsiCode::Reset)),
                [58] => {
                    let mut iter = params.map(|param| param[0]);
                    if let Some(ansi_code) = parse_sgr_color(&mut iter) {
                        *self = self.underline_color(Some(ansi_code));
                    }
                },
                [58, params @ ..] => {
                    let rgb_start = if params.len() > 4 { 2 } else { 1 };
                    let rgb_iter = params[rgb_start..].iter().copied();
                    let mut iter = std::iter::once(params[0]).chain(rgb_iter);
                    if let Some(ansi_code) = parse_sgr_color(&mut iter) {
                        *self = self.underline_color(Some(ansi_code));
                    }
                },
                [59] => *self = self.underline_color(Some(AnsiCode::Reset)),
                [90] => {
                    *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::BrightBlack)))
                },
                [91] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::BrightRed))),
                [92] => {
                    *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::BrightGreen)))
                },
                [93] => {
                    *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::BrightYellow)))
                },
                [94] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::BrightBlue))),
                [95] => {
                    *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::BrightMagenta)))
                },
                [96] => *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::BrightCyan))),
                [97] => {
                    *self = self.foreground(Some(AnsiCode::NamedColor(NamedColor::BrightWhite)))
                },
                [100] => {
                    *self = self.background(Some(AnsiCode::NamedColor(NamedColor::BrightBlack)))
                },
                [101] => *self = self.background(Some(AnsiCode::NamedColor(NamedColor::BrightRed))),
                [102] => {
                    *self = self.background(Some(AnsiCode::NamedColor(NamedColor::BrightGreen)))
                },
                [103] => {
                    *self = self.background(Some(AnsiCode::NamedColor(NamedColor::BrightYellow)))
                },
                [104] => {
                    *self = self.background(Some(AnsiCode::NamedColor(NamedColor::BrightBlue)))
                },
                [105] => {
                    *self = self.background(Some(AnsiCode::NamedColor(NamedColor::BrightMagenta)))
                },
                [106] => {
                    *self = self.background(Some(AnsiCode::NamedColor(NamedColor::BrightCyan)))
                },
                [107] => {
                    *self = self.background(Some(AnsiCode::NamedColor(NamedColor::BrightWhite)))
                },
                _ => {
                    return;
                },
            }
        }
    }
}

impl Display for CharacterStyles {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.foreground == Some(AnsiCode::Reset)
            && self.background == Some(AnsiCode::Reset)
            && self.underline_color == Some(AnsiCode::Reset)
            && self.strike == Some(AnsiCode::Reset)
            && self.hidden == Some(AnsiCode::Reset)
            && self.reverse == Some(AnsiCode::Reset)
            && self.fast_blink == Some(AnsiCode::Reset)
            && self.slow_blink == Some(AnsiCode::Reset)
            && self.underline == Some(AnsiCode::Reset)
            && self.bold == Some(AnsiCode::Reset)
            && self.dim == Some(AnsiCode::Reset)
            && self.italic == Some(AnsiCode::Reset)
        {
            write!(f, "\u{1b}[m")?; // reset all
            return Ok(());
        }
        if let Some(ansi_code) = self.foreground {
            match ansi_code {
                AnsiCode::RgbCode((r, g, b)) => {
                    write!(f, "\u{1b}[38;2;{};{};{}m", r, g, b)?;
                },
                AnsiCode::ColorIndex(color_index) => {
                    write!(f, "\u{1b}[38;5;{}m", color_index)?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[39m")?;
                },
                AnsiCode::NamedColor(named_color) => {
                    write!(f, "\u{1b}[{}m", named_color.to_foreground_ansi_code())?;
                },
                _ => {},
            }
        };
        if let Some(ansi_code) = self.background {
            match ansi_code {
                AnsiCode::RgbCode((r, g, b)) => {
                    write!(f, "\u{1b}[48;2;{};{};{}m", r, g, b)?;
                },
                AnsiCode::ColorIndex(color_index) => {
                    write!(f, "\u{1b}[48;5;{}m", color_index)?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[49m")?;
                },
                AnsiCode::NamedColor(named_color) => {
                    write!(f, "\u{1b}[{}m", named_color.to_background_ansi_code())?;
                },
                _ => {},
            }
        }
        if self.styled_underlines_enabled
            && let Some(ansi_code) = self.underline_color
        {
            match ansi_code {
                AnsiCode::RgbCode((r, g, b)) => {
                    write!(f, "\u{1b}[58:2::{}:{}:{}m", r, g, b)?;
                },
                AnsiCode::ColorIndex(color_index) => {
                    write!(f, "\u{1b}[58:5:{}m", color_index)?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[59m")?;
                },
                _ => {},
            }
        };
        if let Some(ansi_code) = self.strike {
            match ansi_code {
                AnsiCode::On => {
                    write!(f, "\u{1b}[9m")?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[29m")?;
                },
                _ => {},
            }
        }
        if let Some(ansi_code) = self.hidden {
            match ansi_code {
                AnsiCode::On => {
                    write!(f, "\u{1b}[8m")?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[28m")?;
                },
                _ => {},
            }
        }
        if let Some(ansi_code) = self.reverse {
            match ansi_code {
                AnsiCode::On => {
                    write!(f, "\u{1b}[7m")?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[27m")?;
                },
                _ => {},
            }
        }
        if let Some(ansi_code) = self.fast_blink {
            match ansi_code {
                AnsiCode::On => {
                    write!(f, "\u{1b}[6m")?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[25m")?;
                },
                _ => {},
            }
        }
        if let Some(ansi_code) = self.slow_blink {
            match ansi_code {
                AnsiCode::On => {
                    write!(f, "\u{1b}[5m")?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[25m")?;
                },
                _ => {},
            }
        }
        if let Some(ansi_code) = self.bold {
            match ansi_code {
                AnsiCode::On => {
                    write!(f, "\u{1b}[1m")?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[22m")?;
                },
                _ => {},
            }
        }
        if let Some(ansi_code) = self.underline {
            match ansi_code {
                AnsiCode::Underline(None) => {
                    write!(f, "\u{1b}[4m")?;
                },
                AnsiCode::Underline(Some(styled)) => {
                    if self.styled_underlines_enabled {
                        match styled {
                            AnsiStyledUnderline::Double => {
                                write!(f, "\u{1b}[4:2m")?;
                            },
                            AnsiStyledUnderline::Undercurl => {
                                write!(f, "\u{1b}[4:3m")?;
                            },
                            AnsiStyledUnderline::Underdotted => {
                                write!(f, "\u{1b}[4:4m")?;
                            },
                            AnsiStyledUnderline::Underdashed => {
                                write!(f, "\u{1b}[4:5m")?;
                            },
                        }
                    }
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[24m")?;
                },
                _ => {},
            }
        }

        if let Some(ansi_code) = self.dim {
            match ansi_code {
                AnsiCode::On => {
                    write!(f, "\u{1b}[2m")?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[22m")?;
                    // ⬑ this SGR also clears bold, so reapply it
                    if let Some(AnsiCode::On) = self.bold {
                        write!(f, "\u{1b}[1m")?;
                    }
                },
                _ => {},
            }
        }
        if let Some(ansi_code) = self.italic {
            match ansi_code {
                AnsiCode::On => {
                    write!(f, "\u{1b}[3m")?;
                },
                AnsiCode::Reset => {
                    write!(f, "\u{1b}[23m")?;
                },
                _ => {},
            }
        };
        Ok(())
    }
}

impl From<StyleDeclaration> for CharacterStyles {
    fn from(declaration: StyleDeclaration) -> Self {
        RESET_STYLES.foreground(Some(declaration.base.into()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum LinkAnchor {
    Start(u32),
    End,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum CharsetIndex {
    #[default]
    G0,
    G1,
    G2,
    G3,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum StandardCharset {
    #[default]
    Ascii,
    UK,
    SpecialCharacterAndLineDrawing,
}

impl StandardCharset {
    /// Switch/Map character to the active charset. Ascii is the common case and
    /// for that we want to do as little as possible.
    #[inline]
    pub fn map(self, c: char) -> char {
        match self {
            StandardCharset::Ascii => c,
            StandardCharset::UK => match c {
                '#' => '£',
                _ => c,
            },
            StandardCharset::SpecialCharacterAndLineDrawing => match c {
                '`' => '◆',
                'a' => '▒',
                'b' => '␉',
                'c' => '␌',
                'd' => '␍',
                'e' => '␊',
                'f' => '°',
                'g' => '±',
                'h' => '␤',
                'i' => '␋',
                'j' => '┘',
                'k' => '┐',
                'l' => '┌',
                'm' => '└',
                'n' => '┼',
                'o' => '⎺',
                'p' => '⎻',
                'q' => '─',
                'r' => '⎼',
                's' => '⎽',
                't' => '├',
                'u' => '┤',
                'v' => '┴',
                'w' => '┬',
                'x' => '│',
                'y' => '≤',
                'z' => '≥',
                '{' => 'π',
                '|' => '≠',
                '}' => '£',
                '~' => '·',
                _ => c,
            },
        }
    }
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Charsets([StandardCharset; 4]);

impl Index<CharsetIndex> for Charsets {
    type Output = StandardCharset;

    fn index(&self, index: CharsetIndex) -> &StandardCharset {
        &self.0[index as usize]
    }
}

impl IndexMut<CharsetIndex> for Charsets {
    fn index_mut(&mut self, index: CharsetIndex) -> &mut StandardCharset {
        &mut self.0[index as usize]
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub enum CursorShape {
    Initial,
    Block,
    BlinkingBlock,
    Underline,
    BlinkingUnderline,
    Beam,
    BlinkingBeam,
}

impl CursorShape {
    pub fn get_csi_str(&self) -> &str {
        match self {
            CursorShape::Initial => "\u{1b}[0 q",
            CursorShape::Block => "\u{1b}[2 q",
            CursorShape::BlinkingBlock => "\u{1b}[1 q",
            CursorShape::Underline => "\u{1b}[4 q",
            CursorShape::BlinkingUnderline => "\u{1b}[3 q",
            CursorShape::Beam => "\u{1b}[6 q",
            CursorShape::BlinkingBeam => "\u{1b}[5 q",
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Cursor {
    pub x: usize,
    pub y: usize,
    pub pending_styles: RcCharacterStyles,
    pub charsets: Charsets,
    shape: CursorShape,
}

impl Cursor {
    pub fn new(x: usize, y: usize, styled_underlines: bool) -> Self {
        Cursor {
            x,
            y,
            pending_styles: RESET_STYLES
                .enable_styled_underlines(styled_underlines)
                .into(),
            charsets: Default::default(),
            shape: CursorShape::Initial,
        }
    }
    pub fn change_shape(&mut self, shape: CursorShape) {
        self.shape = shape;
    }
    pub fn get_shape(&self) -> CursorShape {
        self.shape
    }
}

pub struct TerminalCharacter {
    pub character: char,
    pub styles: RcCharacterStyles,
    // Width, the explicit flag and any code points attached after `character`, packed into one
    // u32 so the cell stays 16 bytes (the layout follows Zellij's, with one width bit given to
    // the explicit flag):
    //
    //   bits 0..7   width in columns (0-127), see `width()`; real widths are 0..=2
    //   bit  7      `is_explicit`: cleared by `mark_implicit_blank` on padding blanks
    //   bits 8..32  the "extra" value, see `extra_value()` and `attached()`:
    //     0                        nothing attached; the cell is just `character`
    //     bit 31 (EXTRA_TAG) clear one attached code point, stored as its scalar value
    //                              (fits, since code points need at most 21 bits)
    //     bit 31 (EXTRA_TAG) set   two or more attached code points; bits 8..31 are an id
    //                              into `cluster_table`, which holds their text and a
    //                              reference count (bumped on clone, released on drop)
    //
    // So `packed > 0xff` means "has attached code points", and the cell's full text is
    // `character` followed by the inline code point or the table entry.
    packed: u32,
}

// This size has significant memory and CPU implications for long lines,
// be careful about allowing it to grow
#[cfg(target_arch = "x86_64")]
const _: [(); 16] = [(); std::mem::size_of::<TerminalCharacter>()];

// The cluster table is thread-local, so a cell's table id means nothing on another thread.
// Cells are kept on one thread by being `!Send`, which they are through the `Rc` inside
// `RcCharacterStyles`. If that ever changes (an `Arc`, say), this stops compiling: the blanket
// impl and the one for `Send` types would both apply.
const _: () = {
    trait AmbiguousIfSend<A> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    struct IsSend;
    impl<T: ?Sized + Send> AmbiguousIfSend<IsSend> for T {}
    fn assert_not_send() {
        <TerminalCharacter as AmbiguousIfSend<_>>::check();
    }
    let _ = assert_not_send;
};

enum Attached {
    None,
    Inline(char),
    Table(u32),
}

// Table references are rare; keeping them out of line keeps the inlined clone and drop of
// every cell down to one branch.
#[cold]
#[inline(never)]
fn retain_cluster(id: u32) {
    cluster_table::retain(id);
}

#[cold]
#[inline(never)]
fn release_cluster(id: u32) {
    cluster_table::release(id);
}

impl Clone for TerminalCharacter {
    #[inline]
    fn clone(&self) -> Self {
        if self.is_tagged() {
            retain_cluster(self.extra_value() & EXTRA_VALUE_MASK);
        }
        TerminalCharacter {
            character: self.character,
            styles: self.styles.clone(),
            packed: self.packed,
        }
    }
}

impl Drop for TerminalCharacter {
    #[inline]
    fn drop(&mut self) {
        if self.is_tagged() {
            release_cluster(self.extra_value() & EXTRA_VALUE_MASK);
        }
    }
}

impl PartialEq for TerminalCharacter {
    // Identical attached texts share one table id, so comparing `packed` compares the text.
    fn eq(&self, other: &Self) -> bool {
        self.character == other.character
            && self.packed == other.packed
            && self.styles == other.styles
    }
}

impl TerminalCharacter {
    #[inline]
    pub fn new(character: char) -> Self {
        Self::new_styled(character, Default::default())
    }

    #[inline]
    pub fn new_styled(character: char, styles: RcCharacterStyles) -> Self {
        TerminalCharacter {
            character,
            styles,
            packed: pack_width(character.width().unwrap_or(0)) | EXPLICIT_BIT,
        }
    }

    #[inline]
    pub fn new_singlewidth(character: char) -> Self {
        Self::new_singlewidth_styled(character, Default::default())
    }

    #[inline]
    pub fn new_singlewidth_styled(character: char, styles: RcCharacterStyles) -> Self {
        TerminalCharacter {
            character,
            styles,
            packed: 1 | EXPLICIT_BIT,
        }
    }

    #[inline]
    pub fn width(&self) -> usize {
        (self.packed & WIDTH_MASK) as usize
    }

    pub(crate) fn mark_implicit_blank(&mut self) {
        if self.character == ' ' {
            self.packed &= !EXPLICIT_BIT;
        }
    }

    pub(crate) fn is_implicit_blank(&self) -> bool {
        self.packed & EXPLICIT_BIT == 0 && self.character == ' '
    }

    fn is_explicit(&self) -> bool {
        self.packed & EXPLICIT_BIT != 0
    }

    #[inline]
    fn is_tagged(&self) -> bool {
        self.packed & 0x8000_0000 != 0
    }

    #[inline]
    fn extra_value(&self) -> u32 {
        self.packed >> EXTRA_SHIFT
    }

    #[inline]
    fn set_extra_value(&mut self, value: u32) {
        self.packed = (self.packed & 0xff) | (value << EXTRA_SHIFT);
    }

    #[inline]
    fn attached(&self) -> Attached {
        let value = self.extra_value();
        if value == 0 {
            Attached::None
        } else if value & EXTRA_TAG != 0 {
            Attached::Table(value & EXTRA_VALUE_MASK)
        } else {
            match char::from_u32(value) {
                Some(c) => Attached::Inline(c),
                None => Attached::None,
            }
        }
    }

    /// Whether code points (combining marks, joiners, selectors) follow `character`.
    #[inline]
    pub fn has_attached(&self) -> bool {
        self.packed > 0xff
    }

    /// Append `c` to the cell's text. Returns `false`, leaving the cell unchanged, when the
    /// cell already holds [`MAX_CODE_POINTS_PER_CELL`] code points or the cluster table is
    /// full; the caller drops the code point.
    pub fn attach(&mut self, c: char) -> bool {
        if c == '\0' {
            return false;
        }
        match self.attached() {
            Attached::None => {
                self.set_extra_value(c as u32);
                true
            },
            Attached::Inline(previous) => {
                let mut buffer = [0u8; 8];
                let first = previous.encode_utf8(&mut buffer).len();
                let second = c.encode_utf8(&mut buffer[first..]).len();
                let Ok(text) = std::str::from_utf8(&buffer[..first + second]) else {
                    return false;
                };
                match cluster_table::intern(text) {
                    Some(id) => {
                        self.set_extra_value(EXTRA_TAG | id);
                        true
                    },
                    None => false,
                }
            },
            Attached::Table(id) => {
                let Some(existing) = cluster_table::text(id) else {
                    return false;
                };
                if existing.chars().count() + 1 >= MAX_CODE_POINTS_PER_CELL {
                    return false;
                }
                let mut text = String::with_capacity(existing.len() + c.len_utf8());
                text.push_str(&existing);
                text.push(c);
                match cluster_table::intern(&text) {
                    Some(new_id) => {
                        cluster_table::release(id);
                        self.set_extra_value(EXTRA_TAG | new_id);
                        true
                    },
                    None => false,
                }
            },
        }
    }

    /// The last code point of the cell's text: what a following cell would join.
    pub fn last_char(&self) -> char {
        match self.attached() {
            Attached::None => self.character,
            Attached::Inline(c) => c,
            Attached::Table(id) => cluster_table::text(id)
                .and_then(|text| text.chars().last())
                .unwrap_or(self.character),
        }
    }

    /// The first attached code point, if any.
    pub fn first_attached(&self) -> Option<char> {
        match self.attached() {
            Attached::None => None,
            Attached::Inline(c) => Some(c),
            Attached::Table(id) => cluster_table::text(id).and_then(|text| text.chars().next()),
        }
    }

    pub fn code_point_count(&self) -> usize {
        match self.attached() {
            Attached::None => 1,
            Attached::Inline(_) => 2,
            Attached::Table(id) => {
                1 + cluster_table::text(id)
                    .map(|text| text.chars().count())
                    .unwrap_or(0)
            },
        }
    }

    /// Append the cell's full text: `character` followed by every attached code point.
    #[inline]
    pub fn push_text_to(&self, out: &mut String) {
        out.push(self.character);
        self.push_attached_to(out);
    }

    /// Append only the attached code points.
    #[inline]
    pub fn push_attached_to(&self, out: &mut String) {
        match self.attached() {
            Attached::None => {},
            Attached::Inline(c) => out.push(c),
            Attached::Table(id) => {
                if let Some(text) = cluster_table::text(id) {
                    out.push_str(&text);
                }
            },
        }
    }

    /// A cell holding `cluster` with an explicit width, as Zellij's `from_cluster` builds the
    /// fixtures its output tests use.
    #[cfg(test)]
    pub(crate) fn from_cluster(cluster: &str, width: usize, styles: RcCharacterStyles) -> Self {
        let mut chars = cluster.chars();
        let mut cell = TerminalCharacter {
            character: chars.next().unwrap_or(' '),
            styles,
            packed: pack_width(width) | EXPLICIT_BIT,
        };
        for c in chars {
            if !cell.attach(c) {
                break;
            }
        }
        cell
    }

    #[cfg(test)]
    pub(crate) fn set_table_id_for_tests(&mut self, id: u32) {
        self.set_extra_value(EXTRA_TAG | (id & EXTRA_VALUE_MASK));
    }

    #[cfg(test)]
    pub(crate) fn table_id_for_tests(&self) -> Option<u32> {
        match self.attached() {
            Attached::Table(id) => Some(id),
            _ => None,
        }
    }

    /// The cell's full text.
    pub fn text(&self) -> String {
        let mut out = String::with_capacity(4);
        self.push_text_to(&mut out);
        out
    }

    /// The width a host that joins clusters would give the cell's whole text.
    pub fn natural_width(&self) -> usize {
        if !self.has_attached() {
            return self.character.width().unwrap_or(0);
        }
        UnicodeWidthStr::width(self.text().as_str())
    }
}

/// Clamp a width into the packed field. Real widths are 0..=2.
#[inline]
fn pack_width(width: usize) -> u32 {
    debug_assert!(width <= MAX_CELL_WIDTH, "cell width {width} out of range");
    width.min(MAX_CELL_WIDTH) as u32
}

impl ::std::fmt::Debug for TerminalCharacter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.has_attached() {
            write!(f, "{}", self.text())
        } else {
            write!(f, "{}", self.character)
        }
    }
}

impl Display for TerminalCharacter {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        if self.has_attached() {
            f.write_str(&self.text())
        } else {
            write!(f, "{}", self.character)
        }
    }
}

// Snapshots carry attached code points as text, never as this thread's table id. The field
// names are the ones the derived format used, plus an optional `attached`, so older snapshots
// restore without marks and older readers ignore the new field.
#[derive(serde::Serialize)]
struct SerializedCharacter<'a> {
    character: char,
    styles: &'a RcCharacterStyles,
    width: u8,
    is_explicit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    attached: Option<String>,
}

#[derive(serde::Deserialize)]
struct DeserializedCharacter {
    character: char,
    styles: RcCharacterStyles,
    width: u8,
    is_explicit: bool,
    #[serde(default)]
    attached: Option<String>,
}

impl serde::Serialize for TerminalCharacter {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SerializedCharacter {
            character: self.character,
            styles: &self.styles,
            width: self.width() as u8,
            is_explicit: self.is_explicit(),
            attached: self.has_attached().then(|| {
                let mut attached = String::new();
                self.push_attached_to(&mut attached);
                attached
            }),
        }
        .serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for TerminalCharacter {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let stored = DeserializedCharacter::deserialize(deserializer)?;
        let mut character = TerminalCharacter {
            character: stored.character,
            styles: stored.styles,
            packed: (stored.width as usize).min(MAX_CELL_WIDTH) as u32
                | if stored.is_explicit { EXPLICIT_BIT } else { 0 },
        };
        // Re-interned on the restoring thread; marks beyond the cell or table limits are
        // dropped, leaving the cell's own character intact.
        for c in stored.attached.iter().flat_map(|text| text.chars()) {
            if !character.attach(c) {
                break;
            }
        }
        Ok(character)
    }
}

pub fn render_first_run_banner(
    columns: usize,
    rows: usize,
    style: &Style,
    run_command: Option<&RunCommand>,
) -> String {
    let middle_row = rows / 2;
    let middle_column = columns / 2;
    match run_command {
        Some(run_command) => {
            let bold_text = RESET_STYLES.bold(Some(AnsiCode::On));
            let command_color_text = RESET_STYLES
                .foreground(Some(AnsiCode::from(
                    style.colors.text_unselected.emphasis_2,
                )))
                .bold(Some(AnsiCode::On));
            let waiting_to_run_text = "Waiting to run: ";
            let command_text = run_command.to_string();
            let waiting_to_run_text_width = waiting_to_run_text.width() + command_text.width();
            let column_start_postion = middle_column.saturating_sub(waiting_to_run_text_width / 2);
            let waiting_to_run_line = format!(
                "\u{1b}[{};{}H{}{}{}{}{}",
                middle_row,
                column_start_postion,
                bold_text,
                waiting_to_run_text,
                command_color_text,
                command_text,
                RESET_STYLES
            );

            let controls_bare_text_first_part = "<";
            let enter_bare_text = "ENTER";
            let controls_bare_text_second_part = "> run, <";
            let esc_bare_text = "ESC";
            let controls_bare_text_third_part = "> drop to shell, <";
            let ctrl_c_bare_text = "Ctrl-c";
            let controls_bare_text_fourth_part = "> exit";
            let controls_color = RESET_STYLES
                .foreground(Some(AnsiCode::from(
                    style.colors.text_unselected.emphasis_0,
                )))
                .bold(Some(AnsiCode::On));
            let controls_line_length = controls_bare_text_first_part.len()
                + enter_bare_text.len()
                + controls_bare_text_second_part.len()
                + esc_bare_text.len()
                + controls_bare_text_third_part.len()
                + ctrl_c_bare_text.len()
                + controls_bare_text_fourth_part.len();
            let controls_column_start_position =
                middle_column.saturating_sub(controls_line_length / 2);
            let controls_line = format!(
                "\u{1b}[{};{}H{}<{}{}{}{}> run, <{}{}{}{}> drop to shell, <{}{}{}{}> exit",
                middle_row + 2,
                controls_column_start_position,
                bold_text,
                controls_color,
                enter_bare_text,
                RESET_STYLES,
                bold_text,
                controls_color,
                esc_bare_text,
                RESET_STYLES,
                bold_text,
                controls_color,
                ctrl_c_bare_text,
                RESET_STYLES,
                bold_text
            );
            format!(
                "\u{1b}[?25l{}{}{}{}",
                RESET_STYLES, waiting_to_run_line, controls_line, RESET_STYLES
            )
        },
        None => {
            let bare_text = "Waiting to start...".to_string();
            let bare_text_width = bare_text.width();
            let column_start_postion = middle_column.saturating_sub(bare_text_width / 2);
            let bold_text = RESET_STYLES.bold(Some(AnsiCode::On));
            let waiting_to_run_line = format!(
                "\u{1b}[?25l\u{1b}[{};{}H{}{}{}",
                middle_row, column_start_postion, bold_text, bare_text, RESET_STYLES
            );

            let controls_bare_text_first_part = "<";
            let enter_bare_text = "ENTER";
            let controls_bare_text_second_part = "> run, <";
            let esc_bare_text = "ESC";
            let controls_bare_text_third_part = "> drop to shell, <";
            let ctrl_c_bare_text = "Ctrl-c";
            let controls_bare_text_fourth_part = "> exit";
            let controls_color = RESET_STYLES
                .foreground(Some(AnsiCode::from(
                    style.colors.text_unselected.emphasis_0,
                )))
                .bold(Some(AnsiCode::On));
            let controls_line_length = controls_bare_text_first_part.len()
                + enter_bare_text.len()
                + controls_bare_text_second_part.len()
                + esc_bare_text.len()
                + controls_bare_text_third_part.len()
                + ctrl_c_bare_text.len()
                + controls_bare_text_fourth_part.len();
            let controls_column_start_position =
                middle_column.saturating_sub(controls_line_length / 2);
            let controls_line = format!(
                "\u{1b}[{};{}H{}<{}{}{}{}> run, <{}{}{}{}> drop to shell, <{}{}{}{}> exit",
                middle_row + 2,
                controls_column_start_position,
                bold_text,
                controls_color,
                enter_bare_text,
                RESET_STYLES,
                bold_text,
                controls_color,
                esc_bare_text,
                RESET_STYLES,
                bold_text,
                controls_color,
                ctrl_c_bare_text,
                RESET_STYLES,
                bold_text
            );
            format!(
                "\u{1b}[?25l{}{}{}{}",
                RESET_STYLES, waiting_to_run_line, controls_line, RESET_STYLES
            )
        },
    }
}

#[cfg(test)]
#[path = "./unit/terminal_character_tests.rs"]
mod terminal_character_tests;
