//! Settings shared with the native terminal client.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Which layers `opacity` applies to. Unset means [`OpacityMode::Background`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpacityMode {
    /// Only the default background (and default padding) shows through, including
    /// a session theme's terminal background in the window's own background
    /// colour; text, coloured cells, the cursor and images stay solid.
    #[default]
    Background,
    /// The whole window fades evenly.
    Everything,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionAsAlt {
    #[default]
    None,
    Both,
    Left,
    Right,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum StartupMode {
    #[default]
    Windowed,
    Maximized,
    Fullscreen,
    Remember,
}

/// What the window padding shows. Unset means [`PaddingColor::Background`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaddingColor {
    /// The window clear colour.
    #[default]
    Background,
    /// Continues the background of the nearest edge cell on every side.
    Extend,
}

/// How a native remote window reaches its host. Unset means [`RemoteTransport::Ssh`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteTransport {
    /// A forward over the SSH connection.
    #[default]
    Ssh,
    /// A QUIC tunnel to a relay that SSH starts. The window uses SSH instead when UDP does not reach
    /// the host, or the host has no relay or no free port for one.
    Quic,
}

/// Fixed interval between idle QUIC probes, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16")]
pub struct QuicKeepAlive(u16);

impl QuicKeepAlive {
    /// Peers without interval support probe every 500 ms.
    pub const LEGACY: Self = Self(500);
    pub const RANGE_ERROR: &'static str = "must be a plain integer from 500 to 30000 milliseconds";

    pub fn millis(self) -> u16 {
        self.0
    }
}

impl Default for QuicKeepAlive {
    fn default() -> Self {
        Self(5000)
    }
}

impl TryFrom<u16> for QuicKeepAlive {
    type Error = &'static str;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        // Keep the shortest interval at the stall threshold and the longest well
        // inside the ten-minute idle timeout.
        match value {
            500..=30000 => Ok(Self(value)),
            _ => Err(Self::RANGE_ERROR),
        }
    }
}

impl std::str::FromStr for QuicKeepAlive {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value
            .parse::<u16>()
            .map_err(|_| Self::RANGE_ERROR)?
            .try_into()
    }
}

/// How far a button stands out of the window or sinks into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ButtonDepth {
    /// `true` draws edges as thick as the font's lines, and `false` draws none.
    Lines(bool),
    /// Logical pixels: positive is raised, 0 flat and negative sunken. KDL accepts
    /// `-`[`MAX_BUTTON_DEPTH`]`..=`[`MAX_BUTTON_DEPTH`].
    Pixels(i32),
}

/// Deepest accepted `button_depth` and `button_pressed_depth`, raised or sunken.
pub const MAX_BUTTON_DEPTH: i32 = 16;

/// One kind of button's edges after defaults: how thick they are, and whether they are sunken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ButtonRelief {
    #[default]
    Flat,
    /// Edges as thick as the font's lines.
    Line { sunken: bool },
    /// Edges this many logical pixels thick, never 0.
    Pixels { depth: u32, sunken: bool },
}

impl ButtonRelief {
    fn of(depth: ButtonDepth) -> Self {
        match depth {
            ButtonDepth::Lines(false) | ButtonDepth::Pixels(0) => Self::Flat,
            ButtonDepth::Lines(true) => Self::Line { sunken: false },
            ButtonDepth::Pixels(depth) => Self::Pixels {
                depth: depth.unsigned_abs(),
                sunken: depth < 0,
            },
        }
    }

    /// The same edges with raised and sunken swapped.
    fn opposite(self) -> Self {
        match self {
            Self::Flat => Self::Flat,
            Self::Line { sunken } => Self::Line { sunken: !sunken },
            Self::Pixels { depth, sunken } => Self::Pixels {
                depth,
                sunken: !sunken,
            },
        }
    }
}

/// How a button's edges are shaded. Unset means [`ButtonEdge::Solid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonEdge {
    /// One light and one dark shade.
    #[default]
    Solid,
    /// Each shade fades into the button's color.
    Soft,
}

/// The font of a kind of button after inheritance. A part that is `None` follows the label's own
/// style, or for the family and size the terminal's.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ButtonFont<'a> {
    pub family: Option<&'a str>,
    pub weight: Option<u16>,
    pub italic: Option<bool>,
    /// In points.
    pub size: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct TerminalConfig {
    #[serde(rename = "font", alias = "font_family")]
    pub font_family: Option<String>,
    pub font_bold: Option<String>,
    pub font_italic: Option<String>,
    pub font_bold_italic: Option<String>,
    pub font_size: Option<f32>,
    pub font_weight: Option<u16>,
    #[serde(rename = "ligatures", alias = "font_ligatures")]
    pub font_ligatures: Option<bool>,
    /// OpenType features in list order: `None` inherits (no explicit features),
    /// `Some(empty)` explicitly requests none. See [`parse_font_feature`].
    pub font_features: Option<Vec<String>>,
    pub system_fonts: Option<bool>,
    pub line_height: Option<f32>,
    pub cell_width: Option<f32>,
    /// Logical pixels, positive downwards; KDL accepts -64..=64.
    pub baseline_offset: Option<i32>,
    /// Logical pixels, positive downwards; KDL accepts -64..=64.
    pub underline_offset: Option<i32>,
    /// Logical pixels added to the font stroke; KDL accepts -64..=64.
    pub underline_thickness: Option<i32>,
    /// Logical pixels on every side; KDL accepts 0..=256. A per-side value
    /// overrides it, see [`TerminalConfig::padding_sides`].
    pub padding: Option<f32>,
    pub padding_top: Option<f32>,
    pub padding_right: Option<f32>,
    pub padding_bottom: Option<f32>,
    pub padding_left: Option<f32>,
    /// Centers rows vertically inside the padding. Columns are always centered.
    pub padding_balance: Option<bool>,
    /// Padding paint mode; unset means [`PaddingColor::Background`].
    pub padding_color: Option<PaddingColor>,
    /// In fullscreen on a panel with a camera notch, draws the first grid rows
    /// beside the notch and starts the rest below it; unset means `false`, see
    /// [`TerminalConfig::notch_mode_enabled`].
    pub notch_mode: Option<bool>,
    /// Notch width in logical pixels, overriding the detected or built-in
    /// value; KDL accepts 0..=1024.
    pub notch_width: Option<f32>,
    /// Notch height in logical pixels, overriding the detected value; KDL
    /// accepts 0..=1024.
    pub notch_height: Option<f32>,
    /// In fullscreen, makes the tab bar as tall as notch mode does, over the whole width where
    /// notch mode does not apply; unset means `false`, see [`TerminalConfig::tall_tabs_enabled`].
    pub tall_tabs: Option<bool>,
    /// Minimum WCAG contrast ratio between displayed text and its background;
    /// KDL accepts [`MIN_CONTRAST`]`..=`[`MAX_CONTRAST`]. Unset means 1.0 (off),
    /// see [`TerminalConfig::minimum_contrast_ratio`].
    pub minimum_contrast: Option<f32>,
    /// Window opacity; KDL accepts 0..=1. Unset means 1.0 (opaque), see
    /// [`TerminalConfig::opacity_value`].
    pub opacity: Option<f32>,
    /// Which layers `opacity` applies to; unset means
    /// [`OpacityMode::Background`], see [`TerminalConfig::opacity_mode_or_default`].
    pub opacity_mode: Option<OpacityMode>,
    /// Asks the compositor to blur what shows through the window; unset means
    /// `false`, see [`TerminalConfig::blur_enabled`]. Blur affects only
    /// see-through pixels and never makes the window transparent itself.
    /// Support depends on the platform; see docs/native-terminal.md.
    pub blur: Option<bool>,
    pub startup_mode: Option<StartupMode>,
    pub initial_columns: Option<u16>,
    pub initial_rows: Option<u16>,
    pub cursor_style: Option<CursorStyle>,
    pub macos_option_as_alt: Option<OptionAsAlt>,
    pub cursor_blink: Option<bool>,
    pub cursor_trail: Option<bool>,
    /// Whether an unfocused window draws an outlined block cursor that does
    /// not blink. Unset means true, see
    /// [`TerminalConfig::cursor_unfocused_hollow_enabled`].
    pub cursor_unfocused_hollow: Option<bool>,
    /// Whether a scrollback scroll the session reports animates; unset means true, see
    /// [`TerminalConfig::smooth_scrolling_enabled`].
    pub smooth_scrolling: Option<bool>,
    /// How long a scroll animation runs, in milliseconds; KDL accepts
    /// [`MIN_SCROLL_ANIMATION_MS`]`..=`[`MAX_SCROLL_ANIMATION_MS`]. Unset means
    /// [`DEFAULT_SCROLL_ANIMATION_MS`], see [`TerminalConfig::scroll_animation_duration_ms`].
    pub scroll_animation_duration: Option<u16>,
    /// Whether scrollback keeps moving after a trackpad flick on Wayland, where the window has to
    /// do that itself; unset means true, see [`TerminalConfig::scroll_momentum_enabled`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_momentum: Option<bool>,
    /// How quickly that movement slows down; KDL accepts [`MIN_SCROLL_MOMENTUM_FRICTION`]`..=`
    /// [`MAX_SCROLL_MOMENTUM_FRICTION`]. Unset means [`DEFAULT_SCROLL_MOMENTUM_FRICTION`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scroll_momentum_friction: Option<f32>,
    /// Whether a bookmark shortcut slides a session that stayed connected into place; unset
    /// means true, see [`TerminalConfig::bookmark_swipe_enabled`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark_swipe: Option<bool>,
    /// How long that slide runs, in milliseconds, in the range of `scroll_animation_duration`.
    /// Unset means [`DEFAULT_BOOKMARK_SWIPE_MS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookmark_swipe_duration: Option<u16>,
    /// How far tabs, key hints, pane titles and other buttons stand out; unset means
    /// [`ButtonDepth::Lines`]`(true)`, see [`TerminalConfig::button_relief`].
    pub button_depth: Option<ButtonDepth>,
    pub open_links: Option<bool>,
    pub middle_click_paste: Option<bool>,
    /// The transport of native remote windows, read on the window's machine; unset means
    /// [`RemoteTransport::Ssh`], see [`TerminalConfig::remote_transport_or_default`].
    /// Skipped when unset, so a native resume record without it keeps its bytes and an
    /// image that predates the setting still reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_transport: Option<RemoteTransport>,
    /// Read on the window's machine with the transport. Unset means 5000 ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quic_keep_alive_ms: Option<QuicKeepAlive>,
    /// Draws typed text in native remote windows before the server answers, read on the
    /// window's machine; unset means `false`, see [`TerminalConfig::predictive_echo_enabled`].
    /// Skipped when unset for the same reason as `remote_transport`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub predictive_echo: Option<bool>,
    /// How far a selected button stands out; unset means the opposite of `button_depth`, see
    /// [`TerminalConfig::pressed_button_relief`]. This and the settings below are skipped when
    /// unset for the same reason as `remote_transport`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button_pressed_depth: Option<ButtonDepth>,
    /// How button edges are shaded; unset means [`ButtonEdge::Solid`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button_edge: Option<ButtonEdge>,
    /// The family of button labels, which need not be monospace. Unset or blank means the
    /// terminal's own, see [`TerminalConfig::button_font`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button_font: Option<String>,
    /// KDL accepts 100..=900. Unset keeps each label's own regular or bold weight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button_font_weight: Option<u16>,
    /// Unset keeps each label's own slant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button_font_italic: Option<bool>,
    /// Points; KDL accepts 3..=384. Unset means `font_size`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub button_font_size: Option<f32>,
    /// The family of pane titles. Unset means `button_font`, and blank the terminal's own, see
    /// [`TerminalConfig::title_font`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_font: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_font_weight: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_font_italic: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_font_size: Option<f32>,
    /// A PNG or JPEG file on the window's machine that a fullscreen window shows behind its content
    /// while `opacity` is below 1. Unset or blank means none, see
    /// [`TerminalConfig::background_image`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_image: Option<String>,
    /// Local image paths keyed by the SSH destination used to open a remote session.
    /// An empty block clears inherited overrides. A blank path disables the image for one host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_background_images: Option<BTreeMap<String, String>>,
}

impl Serialize for TerminalConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Self::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for TerminalConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Older windows serialized this setting even when it was unset.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Settings {
            #[serde(rename = "clipboard_publisher")]
            _publisher: Option<bool>,
            #[serde(flatten, deserialize_with = "TerminalConfig::deserialize")]
            current: TerminalConfig,
        }
        Ok(Settings::deserialize(deserializer)?.current)
    }
}

/// The font size in points when `font_size` is unset.
pub const DEFAULT_FONT_POINTS: f32 = 12.0;
/// The width of a new window in cells when `initial_columns` is unset.
pub const DEFAULT_INITIAL_COLUMNS: u16 = 120;
/// The height of a new window in cells when `initial_rows` is unset.
pub const DEFAULT_INITIAL_ROWS: u16 = 40;
/// The scroll animation length when `scroll_animation_duration` is unset.
pub const DEFAULT_SCROLL_ANIMATION_MS: u16 = 100;
/// The slide between bookmarked sessions when `bookmark_swipe_duration` is unset.
pub const DEFAULT_BOOKMARK_SWIPE_MS: u16 = 200;
/// Shortest accepted `scroll_animation_duration` and `bookmark_swipe_duration`.
pub const MIN_SCROLL_ANIMATION_MS: u16 = 1;
/// Longest accepted `scroll_animation_duration` and `bookmark_swipe_duration`.
pub const MAX_SCROLL_ANIMATION_MS: u16 = 1000;
/// The friction of scroll momentum when `scroll_momentum_friction` is unset. The speed falls by a
/// factor of e in one second divided by this.
pub const DEFAULT_SCROLL_MOMENTUM_FRICTION: f32 = 2.0;
/// Smallest accepted `scroll_momentum_friction`, for the longest glide.
pub const MIN_SCROLL_MOMENTUM_FRICTION: f32 = 0.5;
/// Largest accepted `scroll_momentum_friction`.
pub const MAX_SCROLL_MOMENTUM_FRICTION: f32 = 10.0;

/// Smallest accepted `minimum_contrast`; it leaves every colour unchanged.
pub const MIN_CONTRAST: f32 = 1.0;
/// Largest accepted `minimum_contrast`: black on white.
pub const MAX_CONTRAST: f32 = 21.0;

/// Logical padding per side after precedence: side override, then the
/// `padding` shorthand, then 0.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PaddingSides {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl TerminalConfig {
    /// Resolves each side as `padding_<side>`, else `padding`, else 0. Call it
    /// on the merged configuration so a side from any layer beats a shorthand
    /// from any layer.
    pub fn padding_sides(&self) -> PaddingSides {
        let side = |value: Option<f32>| value.or(self.padding).unwrap_or(0.0);
        PaddingSides {
            top: side(self.padding_top),
            right: side(self.padding_right),
            bottom: side(self.padding_bottom),
            left: side(self.padding_left),
        }
    }

    pub fn padding_balance_enabled(&self) -> bool {
        self.padding_balance.unwrap_or(false)
    }

    /// Whether fullscreen windows lay out around a camera notch; unset means `false`.
    pub fn notch_mode_enabled(&self) -> bool {
        self.notch_mode.unwrap_or(false)
    }

    /// Whether fullscreen windows have a tall tab bar without a notch too; unset means `false`.
    pub fn tall_tabs_enabled(&self) -> bool {
        self.tall_tabs.unwrap_or(false)
    }

    /// The effective remote transport; unset means [`RemoteTransport::Ssh`].
    pub fn remote_transport_or_default(&self) -> RemoteTransport {
        self.remote_transport.unwrap_or_default()
    }

    /// Whether remote windows draw typed text before its echo; unset means `false`.
    pub fn predictive_echo_enabled(&self) -> bool {
        self.predictive_echo.unwrap_or(false)
    }

    /// The effective blur request; unset means `false`.
    pub fn blur_enabled(&self) -> bool {
        self.blur.unwrap_or(false)
    }

    pub fn padding_color_mode(&self) -> PaddingColor {
        self.padding_color.unwrap_or_default()
    }

    /// The effective minimum contrast ratio; unset means [`MIN_CONTRAST`] (off).
    pub fn minimum_contrast_ratio(&self) -> f32 {
        self.minimum_contrast.unwrap_or(MIN_CONTRAST)
    }

    /// Whether a jumping cursor draws a trail; unset means true.
    pub fn cursor_trail_enabled(&self) -> bool {
        self.cursor_trail.unwrap_or(true)
    }

    /// Whether Ctrl+click opens links; unset means true.
    pub fn open_links_enabled(&self) -> bool {
        self.open_links.unwrap_or(true)
    }

    /// Whether the middle mouse button pastes; unset means true.
    pub fn middle_click_paste_enabled(&self) -> bool {
        self.middle_click_paste.unwrap_or(true)
    }

    /// Whether an unfocused window draws a hollow cursor; unset means true.
    pub fn cursor_unfocused_hollow_enabled(&self) -> bool {
        self.cursor_unfocused_hollow.unwrap_or(true)
    }

    /// Whether reported scrollback scrolls animate; unset means true.
    pub fn smooth_scrolling_enabled(&self) -> bool {
        self.smooth_scrolling.unwrap_or(true)
    }

    /// The edges of a button that is not selected; unset means a raised line.
    pub fn button_relief(&self) -> ButtonRelief {
        ButtonRelief::of(self.button_depth.unwrap_or(ButtonDepth::Lines(true)))
    }

    /// The edges of a selected button; unset means the opposite of [`Self::button_relief`].
    /// `true` is a sunken line, the usual look of a selected button.
    pub fn pressed_button_relief(&self) -> ButtonRelief {
        match self.button_pressed_depth {
            None => self.button_relief().opposite(),
            Some(ButtonDepth::Lines(true)) => ButtonRelief::Line { sunken: true },
            Some(depth) => ButtonRelief::of(depth),
        }
    }

    pub fn button_edge_or_default(&self) -> ButtonEdge {
        self.button_edge.unwrap_or_default()
    }

    /// The size of the terminal's font in points; unset means [`DEFAULT_FONT_POINTS`].
    pub fn font_size_points(&self) -> f32 {
        self.font_size.unwrap_or(DEFAULT_FONT_POINTS)
    }

    /// The weight of normal text; unset means 400 (regular).
    pub fn font_weight_or_default(&self) -> u16 {
        self.font_weight.unwrap_or(400)
    }

    /// Whether the font may join characters; unset means true.
    pub fn ligatures_enabled(&self) -> bool {
        self.font_ligatures.unwrap_or(true)
    }

    /// Whether installed fonts are searched; unset means true.
    pub fn system_fonts_enabled(&self) -> bool {
        self.system_fonts.unwrap_or(true)
    }

    /// The row height as a multiple of the font's own; unset means 1.0.
    pub fn line_height_or_default(&self) -> f32 {
        self.line_height.unwrap_or(1.0)
    }

    /// The column width as a multiple of the font's own; unset means 1.0.
    pub fn cell_width_or_default(&self) -> f32 {
        self.cell_width.unwrap_or(1.0)
    }

    /// The font of button labels.
    pub fn button_font(&self) -> ButtonFont<'_> {
        ButtonFont {
            family: named(self.button_font.as_deref()),
            weight: self.button_font_weight,
            italic: self.button_font_italic,
            size: self.button_font_size,
        }
    }

    /// The font of pane titles, which takes each part that `title_font*` leaves unset from
    /// [`Self::button_font`].
    pub fn title_font(&self) -> ButtonFont<'_> {
        let buttons = self.button_font();
        ButtonFont {
            family: match &self.title_font {
                Some(family) => named(Some(family)),
                None => buttons.family,
            },
            weight: self.title_font_weight.or(buttons.weight),
            italic: self.title_font_italic.or(buttons.italic),
            size: self.title_font_size.or(buttons.size),
        }
    }

    /// The scroll animation length in milliseconds; unset means
    /// [`DEFAULT_SCROLL_ANIMATION_MS`].
    pub fn scroll_animation_duration_ms(&self) -> u16 {
        self.scroll_animation_duration
            .unwrap_or(DEFAULT_SCROLL_ANIMATION_MS)
    }

    /// Whether scrollback keeps moving after a trackpad flick; unset means true.
    pub fn scroll_momentum_enabled(&self) -> bool {
        self.scroll_momentum.unwrap_or(true)
    }

    /// The friction of that movement; unset means [`DEFAULT_SCROLL_MOMENTUM_FRICTION`].
    pub fn scroll_momentum_friction_or_default(&self) -> f32 {
        self.scroll_momentum_friction
            .unwrap_or(DEFAULT_SCROLL_MOMENTUM_FRICTION)
    }

    /// Whether bookmark shortcuts slide between connected sessions; unset means true.
    pub fn bookmark_swipe_enabled(&self) -> bool {
        self.bookmark_swipe.unwrap_or(true)
    }

    /// The length of that slide in milliseconds; unset means [`DEFAULT_BOOKMARK_SWIPE_MS`].
    pub fn bookmark_swipe_duration_ms(&self) -> u16 {
        self.bookmark_swipe_duration
            .unwrap_or(DEFAULT_BOOKMARK_SWIPE_MS)
    }

    /// The effective window opacity; unset means 1.0 (opaque).
    pub fn opacity_value(&self) -> f32 {
        self.opacity.unwrap_or(1.0)
    }

    /// The configured background image, whether or not `opacity` lets it show.
    pub fn background_image(&self) -> Option<&str> {
        named(self.background_image.as_deref())
    }

    /// A local session or an unlisted host uses the window's default picture.
    pub fn background_image_for(&self, remote_host: Option<&str>) -> Option<&str> {
        match remote_host.and_then(|host| self.remote_background_images.as_ref()?.get(host)) {
            Some(path) => named(Some(path)),
            None => self.background_image(),
        }
    }

    /// The effective opacity mode; unset means [`OpacityMode::Background`].
    pub fn opacity_mode_or_default(&self) -> OpacityMode {
        self.opacity_mode.unwrap_or_default()
    }
}

/// A name that is not blank.
fn named(name: Option<&str>) -> Option<&str> {
    name.filter(|name| !name.trim().is_empty())
}

/// Parses one `font_features` entry: an optional single leading `+` (on, the
/// default) or `-` (off), then exactly four printable ASCII bytes
/// (`0x21..=0x7e`). Values other than on/off (such as `cv01=2`) are not supported.
/// Returns the tag and its value (1 = on, 0 = off).
pub fn parse_font_feature(text: &str) -> Option<([u8; 4], u16)> {
    let (value, tag) = match text.as_bytes().first() {
        Some(b'-') => (0, &text[1..]),
        Some(b'+') => (1, &text[1..]),
        _ => (1, text),
    };
    let tag: [u8; 4] = tag.as_bytes().try_into().ok()?;
    tag.iter()
        .all(|byte| (0x21..=0x7e).contains(byte))
        .then_some((tag, value))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorStyle {
    Block,
    Bar,
    Underline,
}

#[cfg(test)]
#[path = "../unit/native_terminal.rs"]
mod tests;
