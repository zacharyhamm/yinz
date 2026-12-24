//! Notch mode: in fullscreen on a panel with a camera notch, the first grid rows
//! are drawn in the strip beside the notch and the rest of the grid starts below
//! it. The rows there can be closer together than cells are high. Their columns
//! under the notch form the top-row cutout, which the session passes to the tab
//! bar so it lays its parts out around it.
//!
//! `tall_tabs` reserves the same band in any other fullscreen window. Nothing is hidden there, so
//! the cutout has rows but no columns.
//!
//! Asahi Linux shows the notch area when `appledrm.show_notch=1` and records the
//! notch height in the display controller's device-tree node. The width is not
//! recorded anywhere, so it comes from a table of measured models or from the
//! `notch_width` setting.

use crate::text::font::TextSpan;
use std::path::Path;
use yinz_types::input::native_terminal::TerminalConfig;

/// The notch in the window's physical pixels, centred horizontally at the top of its panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NotchGeometry {
    pub width: u32,
    pub height: u32,
}

/// What the device tree says about the built-in panel's notch, before settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DetectedNotch {
    /// `apple,notch-height` in physical pixels, unless the driver keeps the notch area off
    /// the display.
    pub height: Option<u32>,
    /// The machine's model string, used to look up the notch width.
    pub model: Option<String>,
}

/// Measured notch widths in physical pixels, by device-tree model string.
const KNOWN_WIDTHS: &[(&str, u32)] = &[("Apple MacBook Air (13-inch, M2, 2022)", 330)];

impl DetectedNotch {
    /// Reads the notch from the running system's device tree and display driver.
    pub(crate) fn detect() -> Self {
        Self::detect_in(
            Path::new("/sys/firmware/devicetree/base"),
            Path::new("/sys/module/appledrm/parameters/show_notch"),
        )
    }

    /// Reads the notch from a device tree rooted at `base`: the model string and
    /// the first display controller (`soc/dcp*`) with an `apple,notch-height`.
    /// The device tree records that height whether or not the display shows the
    /// notch area: `show_notch` is the driver parameter that says, `N` by default.
    pub(crate) fn detect_in(base: &Path, show_notch: &Path) -> Self {
        let model = std::fs::read(base.join("model")).ok().map(|bytes| {
            String::from_utf8_lossy(&bytes)
                .trim_end_matches('\0')
                .trim()
                .to_owned()
        });
        let cropped = std::fs::read_to_string(show_notch).is_ok_and(|shown| shown.trim() == "N");
        let height = (!cropped)
            .then(|| std::fs::read_dir(base.join("soc")).ok())
            .flatten()
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("dcp"))
            .find_map(|entry| std::fs::read(entry.path().join("apple,notch-height")).ok())
            .and_then(|bytes| Some(u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?)))
            .filter(|height| *height > 0);
        Self { height, model }
    }

    /// The notch for `settings` at `scale`. Logical `notch_width` and
    /// `notch_height` settings win over the device tree and the width table, whose
    /// panel pixels `pixel_ratio` window pixels each cover.
    /// `None` when either dimension is unknown or zero.
    pub(crate) fn geometry(
        &self,
        settings: &TerminalConfig,
        scale: f64,
        pixel_ratio: f64,
    ) -> Option<NotchGeometry> {
        let physical = |logical: f32| (f64::from(logical) * scale).round().max(0.0) as u32;
        let measured = |panel: u32| (f64::from(panel) * pixel_ratio).round() as u32;
        let height = settings
            .notch_height
            .map(physical)
            .or(self.height.map(measured))?;
        let width = settings.notch_width.map(physical).or_else(|| {
            let model = self.model.as_deref()?;
            KNOWN_WIDTHS
                .iter()
                .find(|(known, _)| *known == model)
                .map(|(_, width)| measured(*width))
        })?;
        (width > 0 && height > 0).then_some(NotchGeometry { width, height })
    }

    /// How high a tall tab bar is on `panel` so that it looks as it does beside the notch.
    /// `None` when the notch's height there is unknown or zero.
    pub(crate) fn tall_height(
        &self,
        settings: &TerminalConfig,
        scale: f64,
        panel: Panel,
    ) -> Option<u32> {
        let height = match (settings.notch_height, panel) {
            (Some(logical), _) => f64::from(logical) * scale,
            (None, Panel::BuiltIn { pixel_ratio }) => f64::from(self.height?) * pixel_ratio,
            (None, Panel::Other { built_in_scale }) => {
                f64::from(self.height?) / built_in_scale.filter(|scale| *scale > 0.0)? * scale
            },
        };
        Some(height.round() as u32).filter(|height| *height > 0)
    }
}

/// Where a tall tab bar is shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Panel {
    /// On the panel that has the notch, whose pixels `pixel_ratio` window pixels each cover.
    BuiltIn { pixel_ratio: f64 },
    /// On another monitor, with the scale of the built-in panel if that is on.
    Other { built_in_scale: Option<f64> },
}

/// Whether a monitor named `name` may be the built-in panel the notch belongs
/// to. External outputs (DisplayPort, HDMI and the like) never are. A monitor
/// that reports no name gets the benefit of the doubt.
pub(crate) fn builtin_panel(name: Option<&str>) -> bool {
    const BUILTIN_CONNECTORS: &[&str] = &["eDP", "LVDS", "DSI"];
    name.is_none_or(|name| {
        BUILTIN_CONNECTORS
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name.contains("Built-in")
    })
}

/// Whether a window may turn out to be beside a notch once its output is known, which on Wayland
/// is only after its first frame.
pub(crate) fn undecided(enabled: bool, fullscreen: bool, output_known: bool) -> bool {
    enabled && fullscreen && !output_known
}

/// The band that notch mode or a tall tab bar reserves at the top of the window, in physical
/// pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NotchBand {
    /// Without a width, this is a tall tab bar that has no notch.
    pub notch: NotchGeometry,
    /// The window width the notch is centred in.
    pub window_width: u32,
    /// Whether the session lays its tab bar out over several rows, so that as many as fit
    /// go beside the notch.
    pub multirow: bool,
    /// The rows of a cell that its letters use. Rows in the band can give up the others.
    pub text: TextSpan,
    /// Compact cell and text heights when the window lays out a compact tab bar.
    pub compact: Option<(u32, u32)>,
    /// The least space between the letters of two rows.
    pub gap: u32,
    /// The most rows to put in the height, even if more fit.
    pub most_rows: u32,
    /// Whether to add a cell to the height, and one row, for the tab groups. The grid has as many
    /// rows with it as without it, so the window reports no other size when groups come and go.
    pub group_row: bool,
}

impl NotchBand {
    /// A tall tab bar's band of this height, without a notch.
    pub(crate) fn tall(height: u32) -> NotchGeometry {
        NotchGeometry { width: 0, height }
    }

    /// The band's height: the notch height, or one cell when a single row's cell is taller, and
    /// a cell for the tab groups.
    pub(crate) fn height(self, cell_height: u32) -> u32 {
        let group_row = if self.has_group_row(cell_height) {
            cell_height.max(1)
        } else {
            0
        };
        self.height_without_groups(cell_height) + group_row
    }

    fn height_without_groups(self, cell_height: u32) -> u32 {
        if self.rows_without_groups(cell_height) > 1 {
            self.notch.height
        } else {
            self.notch.height.max(cell_height.max(1))
        }
    }

    /// How many grid rows the band holds: as many as fit in it without cutting ASCII letters,
    /// and at least one.
    pub(crate) fn rows(self, cell_height: u32) -> u32 {
        self.rows_without_groups(cell_height) + u32::from(self.has_group_row(cell_height))
    }

    /// Whether there is a row for the tab groups. Normal letters have room for it, but the rows of
    /// a compact bar do not divide evenly, so its letters may not.
    fn has_group_row(self, cell_height: u32) -> bool {
        let rows = self.rows_without_groups(cell_height) + 1;
        let height = self.height_without_groups(cell_height) + cell_height.max(1);
        let pitch = cell_height.max(1).min(height / rows);
        self.group_row
            && self.compact.is_none_or(|(cell, text)| {
                (1..=rows).all(|base| (base * cell_height / cell.max(1)) * text <= base * pitch)
            })
    }

    fn rows_without_groups(self, cell_height: u32) -> u32 {
        if !self.multirow {
            return 1;
        }
        let whole = self.notch.height / cell_height.max(1);
        let tight = (self.notch.height + self.gap) / (self.text.height + self.gap).max(1);
        let mut rows = whole.max(tight).min(self.most_rows).max(1);
        if let Some((cell, text)) = self.compact {
            // A centred tab can occupy any suffix of the band. Only a bar covering the
            // whole band gets the extra pixels outside the frame's evenly spaced rows.
            for base in 1..=rows.min(cell) {
                let needed = (base * cell_height / cell) * text;
                if needed > self.notch.height {
                    return (base - 1).max(1);
                }
                // At `cell` rows the density is exact, so no longer suffix needs a larger pitch.
                let pitch = needed.div_ceil(base).max(1);
                rows = rows.min((self.notch.height / pitch).max(base));
                if rows == base {
                    break;
                }
            }
        }
        rows
    }

    /// The height of each of the band's rows: a cell, or less if only that makes them fit.
    pub(crate) fn row_pitch(self, cell_height: u32) -> u32 {
        let cell = cell_height.max(1);
        match self.rows(cell_height) {
            1 => cell,
            rows => cell.min(self.height(cell_height) / rows),
        }
    }

    /// How much is cut off the top of each of the band's rows, which centres the letters in
    /// what is left.
    pub(crate) fn row_crop(self, cell_height: u32) -> u32 {
        let pitch = self.row_pitch(cell_height);
        let above = pitch.saturating_sub(self.text.height) / 2;
        let cut = cell_height.max(1) - pitch;
        self.text.top.saturating_sub(above).min(cut)
    }

    /// The height of the band's rows together.
    pub(crate) fn rows_height(self, cell_height: u32) -> u32 {
        self.rows(cell_height) * self.row_pitch(cell_height)
    }

    /// The y of the first row inside the band, centring the band's rows on it.
    pub(crate) fn first_row_y(self, cell_height: u32) -> u32 {
        (self.height(cell_height) - self.rows_height(cell_height)) / 2
    }

    /// The notch's horizontal pixel span `[left, right)` in the window.
    pub(crate) fn notch_span(self) -> (u32, u32) {
        let width = self.notch.width.min(self.window_width);
        let left = (self.window_width - width) / 2;
        (left, left + width)
    }

    /// The grid columns of the band's rows that the notch covers, even partly,
    /// for a grid whose left edge is at `grid_left` with `cols` columns of
    /// `cell_width` pixels. `None` when the notch misses the grid.
    pub(crate) fn cutout(
        self,
        grid_left: i32,
        cell_width: u32,
        cols: usize,
    ) -> Option<(usize, usize)> {
        let cell_width = i64::from(cell_width.max(1));
        let (left, right) = self.notch_span();
        let (left, right) = (
            i64::from(left) - i64::from(grid_left),
            i64::from(right) - i64::from(grid_left),
        );
        let cols = cols as i64;
        let start = left.div_euclid(cell_width).clamp(0, cols);
        // Ceiling division so a column the notch covers only partly is included.
        let end = (right + cell_width - 1)
            .div_euclid(cell_width)
            .clamp(0, cols);
        (start < end).then_some((start as usize, end as usize))
    }
}

#[cfg(test)]
#[path = "../unit/notch_tests.rs"]
mod tests;
