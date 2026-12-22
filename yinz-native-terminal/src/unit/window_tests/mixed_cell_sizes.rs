use super::{
    effective_font_options, embedded_settings, pointer_cell, pointer_past_grid, uniform, Geometry,
};
use crate::emulation::screen_buffer::TermSize;
use crate::render::atlas::GlyphCache;
use crate::render::scene::{test_helpers::build, CellRect, PixelRect};
use crate::testing::painter::Painter;
use crate::text::font::CellMetrics;
use std::collections::BTreeMap;
use yinz_ipc::ipc::ClientToServerMsg;
use yinz_types::structured_render::{PaneRect, PANE_FRAMED};

fn cache(points: f32, scale: f64) -> GlyphCache {
    let mut settings = embedded_settings();
    settings.font_size = Some(points);
    settings.font_ligatures = Some(true);
    let options = effective_font_options(&settings, 1.0, scale);
    GlyphCache::new(options.stack(1.0).unwrap())
}

fn fit(width: u32, height: u32, cell: (u32, u32)) -> Option<TermSize> {
    let cols = (width / cell.0).min(4096) as usize;
    let rows = (height / cell.1).min(4096) as usize;
    (cols > 0 && rows > 0).then_some(TermSize { cols, rows })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Grid {
    content: PixelRect,
    occupied: PixelRect,
    metrics: CellMetrics,
    size: TermSize,
}

impl Grid {
    fn new(content: PixelRect, metrics: CellMetrics) -> Option<Self> {
        let size = fit(
            (content.right - content.left) as u32,
            (content.bottom - content.top) as u32,
            (metrics.width, metrics.height),
        )?;
        let occupied = PixelRect {
            right: content.left + (size.cols as u32 * metrics.width) as i32,
            bottom: content.top + (size.rows as u32 * metrics.height) as i32,
            ..content
        };
        Some(Self {
            content,
            occupied,
            metrics,
            size,
        })
    }

    fn hit(self, x: i32, y: i32) -> Option<(usize, usize)> {
        let origin = (self.occupied.left, self.occupied.top);
        let point = (f64::from(x), f64::from(y));
        (!pointer_past_grid(point, origin, self.metrics, self.size))
            .then(|| pointer_cell(point, origin, self.metrics, self.size))
    }

    fn check_edges(self) {
        let r = self.occupied;
        let last = Some((self.size.rows - 1, self.size.cols - 1));
        assert_eq!(
            self.hit(
                r.right - self.metrics.width as i32 / 2,
                r.bottom - self.metrics.height as i32 / 2
            ),
            last
        );
        assert_eq!(self.hit(r.right - 1, r.bottom - 1), last);
        for x in r.right..=self.content.right {
            assert_eq!(self.hit(x, r.bottom - 1), None);
        }
        for y in r.bottom..=self.content.bottom {
            assert_eq!(self.hit(r.right - 1, y), None);
        }
        assert_eq!(self.hit(r.left - 1, r.top), None);
        assert_eq!(self.hit(r.left, r.top - 1), None);
    }
}

#[test]
fn whole_cells_only() {
    assert_eq!(
        fit(800, 480, (10, 20)),
        Some(TermSize { cols: 80, rows: 24 })
    );
    assert_eq!(
        fit(800, 480, (8, 16)),
        Some(TermSize {
            cols: 100,
            rows: 30
        })
    );
    assert_eq!(
        fit(5000, 6000, (1, 1)),
        Some(TermSize {
            cols: 4096,
            rows: 4096
        })
    );
    let metrics = cache(9.6, 1.0).metrics();
    let tiny = PixelRect {
        left: 2,
        top: 3,
        right: 3,
        bottom: 4,
    };
    assert!(Grid::new(tiny, metrics).is_none());
    let uneven = Grid::new(
        PixelRect {
            right: 3 + metrics.width as i32,
            bottom: 4 + metrics.height as i32,
            ..tiny
        },
        metrics,
    )
    .unwrap();
    uneven.check_edges();
}

// Sparse mask coverage in window pixels. Absence leaves the underlying frame alone.
type Ink = BTreeMap<(i32, i32), u8>;

fn paint(grid: Grid, fonts: &mut GlyphCache, ink: &mut Ink) {
    paint_offset(grid, fonts, ink, 0);
}

fn paint_offset(grid: Grid, fonts: &mut GlyphCache, ink: &mut Ink, offset: i32) {
    assert_eq!(grid.metrics, fonts.metrics());
    let TermSize { rows, cols } = grid.size;
    let state = Painter::state(rows, cols, |p| {
        p.hidden_cursor(0, 0);
        p.text(0, 0, "a->b");
        p.text(rows - 1, cols - 1, "M");
    });
    let scene = build(&state, fonts);
    let atlas = fonts.atlases().mask;
    let r = grid.occupied;
    assert_eq!(
        (scene.width as i32, scene.height as i32),
        (r.right - r.left, r.bottom - r.top)
    );
    let clip = r.intersection(&grid.content).unwrap();
    for quad in scene.glyphs {
        let e = quad.entry;
        for dy in 0..e.height {
            for dx in 0..e.width {
                let index = (e.y + dy) * atlas.width() + e.x + dx;
                let alpha = atlas.coverage()[index as usize];
                let x = r.left + quad.x + dx as i32 + offset;
                let y = r.top + quad.y + dy as i32;
                if alpha != 0
                    && x >= clip.left
                    && x < clip.right
                    && y >= clip.top
                    && y < clip.bottom
                {
                    ink.insert((x, y), alpha);
                }
            }
        }
    }
}

fn snapshot(cache: &GlyphCache) -> (usize, usize, crate::render::atlas::AtlasStamp) {
    (
        cache.entries(),
        cache.shaped_runs(),
        cache.atlases().mask.stamp(),
    )
}

fn exercise(scale: f64) -> (Grid, Grid, Ink) {
    let mut normal = cache(12.0, scale);
    let mut compact = cache(9.6, scale);
    let base = normal.metrics();
    let left = PaneRect {
        x: 2,
        y: 1,
        cols: 82,
        rows: 26,
        left: 1,
        right: 1,
        top: 1,
        bottom: 1,
        flags: PANE_FRAMED,
    };
    let right = PaneRect {
        x: left.x + left.cols,
        ..left
    };
    let outer = CellRect::outer_of(&left).pixels(base);
    assert_eq!(outer.right, CellRect::outer_of(&right).pixels(base).left);
    let content = CellRect::content_of(&left).pixels(base);
    let ordinary = Grid::new(content, base).unwrap();
    let dense = Grid::new(content, compact.metrics()).unwrap();
    let neighbor = Grid::new(CellRect::content_of(&right).pixels(base), base).unwrap();
    assert_eq!(ordinary.size, TermSize { cols: 80, rows: 24 });
    assert!(dense.size.cols > ordinary.size.cols && dense.size.rows > ordinary.size.rows);
    for grid in [ordinary, dense, neighbor] {
        grid.check_edges();
        assert_eq!(grid.hit(outer.right, content.top), None);
    }
    let first = neighbor.content;
    assert_eq!(dense.hit(first.left, first.top), None);
    assert_eq!(neighbor.hit(first.left, first.top), Some((0, 0)));

    let window = |metrics| {
        Geometry::calculate(
            outer.right as u32 * 2,
            outer.bottom as u32,
            uniform(0),
            metrics,
        )
        .unwrap()
    };
    let before = window(base);
    let mut baseline = Ink::new();
    paint(ordinary, &mut normal, &mut baseline);
    paint(neighbor, &mut normal, &mut baseline);
    let warm = snapshot(&normal);
    assert!(warm.0 > 0 && warm.1 > 0);
    assert_eq!((compact.entries(), compact.shaped_runs()), (0, 0));

    let mut mixed = Ink::new();
    paint(neighbor, &mut normal, &mut mixed);
    assert!(!mixed.is_empty());
    paint(dense, &mut compact, &mut mixed);
    let hot = snapshot(&compact);
    assert!(hot.0 > 0 && hot.1 > 0);
    assert_eq!(snapshot(&normal), warm);
    let last = (dense.size.rows - 1, dense.size.cols - 1);
    assert!(mixed.keys().any(|&(x, y)| dense.hit(x, y) == Some(last)));
    let outside = |ink: &Ink| {
        ink.iter()
            .filter(|&(&(x, y), _)| ordinary.hit(x, y).is_none())
            .map(|(&p, &a)| (p, a))
            .collect::<Ink>()
    };
    assert_eq!(outside(&mixed), outside(&baseline));

    // Shift real ink halfway across the last cell's right edge.
    let shift = dense.metrics.width as i32 / 2;
    let mut clipped = Ink::new();
    paint_offset(dense, &mut compact, &mut clipped, shift);
    let mut expected = Ink::new();
    let mut discarded = 0;
    for (&(x, y), &alpha) in &mixed {
        if dense.hit(x, y).is_some() {
            if x + shift < dense.occupied.right {
                expected.insert((x + shift, y), alpha);
            } else {
                discarded += 1;
            }
        }
    }
    assert!(discarded > 0);
    assert!(expected.keys().any(|&(x, y)| dense.hit(x, y) == Some(last)));
    assert_eq!(clipped, expected);

    let mut replay = Ink::new();
    paint(neighbor, &mut normal, &mut replay);
    paint(dense, &mut compact, &mut replay);
    assert_eq!(snapshot(&compact), hot);
    assert_eq!(replay, mixed);
    compact = cache(9.6, scale);
    assert_eq!((compact.entries(), compact.shaped_runs()), (0, 0));
    let mut fresh = Ink::new();
    paint(neighbor, &mut normal, &mut fresh);
    paint(dense, &mut compact, &mut fresh);
    assert_eq!(fresh, mixed);
    assert_eq!(snapshot(&normal), warm);

    let after = window(normal.metrics());
    assert!(after.messages(Some(before)).is_empty());
    let resized = Geometry::calculate(
        outer.right as u32 * 2 + base.width,
        outer.bottom as u32,
        uniform(0),
        base,
    )
    .unwrap();
    assert!(resized
        .messages(Some(after))
        .iter()
        .any(|msg| matches!(msg, ClientToServerMsg::TerminalResize { .. })));
    let mut restored = Ink::new();
    paint(ordinary, &mut normal, &mut restored);
    paint(neighbor, &mut normal, &mut restored);
    assert_eq!(restored, baseline);
    (ordinary, dense, mixed)
}

#[test]
fn adjacent_panes_survive_scale_and_reset() {
    let initial = exercise(1.0);
    let scaled = exercise(1.25);
    let expected = if cfg!(target_os = "macos") {
        [
            (&initial, (6, 15), (5, 12), 96),
            (&scaled, (8, 19), (6, 15), 106),
        ]
    } else {
        [
            (&initial, (8, 20), (6, 16), 106),
            (&scaled, (10, 25), (8, 20), 100),
        ]
    };
    for ((normal, compact, _), base, small, cols) in expected {
        assert_eq!((normal.metrics.width, normal.metrics.height), base);
        assert_eq!((compact.metrics.width, compact.metrics.height), small);
        assert_eq!(compact.size, TermSize { cols, rows: 30 });
    }
    assert_eq!(exercise(1.0), initial);
}

#[test]
fn pane_grid_active_stack_measures_every_text_size_and_follows_scale_and_reset() {
    use yinz_types::structured_render::TextScale;
    let sizes = TextScale::all().flat_map(|text| [1.0, 1.25, 1.0].map(|scale| (text, scale)));
    for (text, scale) in sizes {
        let mut settings = embedded_settings();
        settings.font_size = Some(12.0);
        let options = effective_font_options(&settings, 1.0, scale);
        let measured = cache(12.0, scale).scaled_metrics(
            super::pane_raster_size(&settings, text, 1.0, scale),
            &options,
        );
        let expected = cache(12.0 * text.factor(), scale).metrics();
        assert_eq!(
            (measured.width, measured.height),
            (expected.width, expected.height)
        );
    }
}
