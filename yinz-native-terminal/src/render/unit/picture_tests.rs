//! The pictures of apps, over the cells of a window of 768 by 384 pixels.
use super::*;
use crate::render::scene::Rect;
use crate::testing::painter::Painter;
use crate::text::font::FontOptions;

const TARGET: (u32, u32) = (768, 384);
/// Every channel has another value. 0xAARRGGBB.
const COLOR: u32 = 0xff_10_78_dc;
const DRAWN: [u8; 4] = [0x10, 0x78, 0xdc, 0xff];

/// A scene of text that no picture in these tests has a colour of.
struct Window {
    retained: RetainedScene,
    cache: crate::render::atlas::GlyphCache,
}

impl Window {
    fn new() -> Self {
        let state = Painter::state(12, 40, |p| {
            for row in 0..12 {
                p.text(row, 0, "MMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMMM");
            }
        });
        let mut window = Self {
            retained: RetainedScene::new(),
            cache: fixture_cache(&FontOptions::default()),
        };
        draw(&mut window.retained, &state, &mut window.cache);
        window
    }

    fn draw(&self, renderer: &mut Renderer, frame: Frame<'_>) -> Vec<u8> {
        renderer.draw_retained(&self.retained, self.cache.atlases(), TARGET, frame);
        assert_eq!(renderer.gl.error(), glow::NO_ERROR);
        read_framebuffer(renderer)
    }

    fn pictures(&self, renderer: &mut Renderer, pictures: &[PanePicture<'_>]) -> Vec<u8> {
        let frame = Frame {
            pictures,
            ..Default::default()
        };
        self.draw(renderer, frame)
    }
}

fn draw(
    retained: &mut RetainedScene,
    state: &crate::emulation::terminal::TerminalState,
    cache: &mut crate::render::atlas::GlyphCache,
) {
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
    let inputs = SceneInputs {
        state,
        phase: BlinkPhase::On,
        paints: &crate::emulation::color::Paints::default(),
        cursor: CursorOptions::default(),
        hovered_link: None,
        preedit: None,
    };
    retained.refresh(inputs, cache);
}

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> PixelRect {
    PixelRect {
        left,
        top,
        right,
        bottom,
    }
}

/// A picture that nothing covers.
fn picture(pixels: &[u32], size: (u32, u32), origin: (i32, i32)) -> PanePicture<'_> {
    PanePicture {
        source: 1,
        revision: 1,
        size,
        pixels,
        origin,
        regions: vec![rect(
            origin.0,
            origin.1,
            origin.0 + size.0 as i32,
            origin.1 + size.1 as i32,
        )],
    }
}

fn pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    baseline_offset_atlas_retry_pixel(pixels, x, y)
}

/// Each pixel has its own colour, so one that is scaled or moved shows.
fn gradient((width, height): (u32, u32)) -> Vec<u32> {
    (0..height)
        .flat_map(|y| (0..width).map(move |x| 0xff00_0000 | x << 16 | y << 8 | 0x5a))
        .collect()
}

#[test]
fn a_picture_fills_exactly_the_visible_parts_of_its_pane() {
    with_renderer(|renderer| {
        let window = Window::new();
        let text = window.pictures(renderer, &[]);
        let size = (101, 67);
        let pixels = gradient(size);
        // Left and right of something that covers the middle, and a part that sticks out below.
        let regions = vec![
            rect(33, 21, 60, 50),
            rect(75, 21, 134, 50),
            rect(40, 50, 70, 88),
        ];
        let origin = (7, 5);
        let shown = window.draw(
            renderer,
            Frame {
                origin,
                pictures: &[PanePicture {
                    regions: regions.clone(),
                    ..picture(&pixels, size, (33, 21))
                }],
                ..Default::default()
            },
        );
        let moved = window.draw(
            renderer,
            Frame {
                origin,
                ..Default::default()
            },
        );
        assert_ne!(text, moved);
        for y in 0..TARGET.1 {
            for x in 0..TARGET.0 {
                let at = (x as i32 - origin.0, y as i32 - origin.1);
                let inside = regions.iter().any(|region| {
                    (region.left..region.right).contains(&at.0)
                        && (region.top..region.bottom).contains(&at.1)
                });
                let expected = if inside {
                    [(at.0 - 33) as u8, (at.1 - 21) as u8, 0x5a, 0xff]
                } else {
                    pixel(&moved, x, y)
                };
                assert_eq!(pixel(&shown, x, y), expected, "({x}, {y})");
            }
        }
    });
}

#[test]
fn a_translucent_picture_keeps_its_colours_over_the_text() {
    with_renderer(|renderer| {
        let window = Window::new();
        let text = window.pictures(renderer, &[]);
        // Half of this colour, so multiplying by its alpha again makes it darker.
        let pixels = [0x80_08_3c_6e; 64 * 32];
        let shown = window.pictures(renderer, &[picture(&pixels, (64, 32), (16, 16))]);
        for y in 16..48 {
            for x in 16..80 {
                let below = pixel(&text, x, y);
                for (channel, color) in [0x08_u32, 0x3c, 0x6e, 0x80].into_iter().enumerate() {
                    let expected = color + u32::from(below[channel]) * (255 - 0x80) / 255;
                    let actual = u32::from(pixel(&shown, x, y)[channel]);
                    assert!(
                        actual.abs_diff(expected) <= 1,
                        "channel {channel} of ({x}, {y}): {actual}, expected {expected}"
                    );
                }
            }
        }
    });
}

#[test]
fn a_picture_follows_the_rows_of_its_pane_into_a_notch_band() {
    with_renderer(|renderer| {
        let window = Window::new();
        let cell = window.cache.metrics().height;
        let size = (48, 5 * cell);
        let pixels = gradient(size);
        for band in [
            // One whole row beside the notch, and a gap before the rest.
            Band {
                origin: (0, 3),
                height: cell + 9,
                rows: 1,
                cell,
                pitch: cell,
                crop: 0,
            },
            // Two rows that are closer together than cells.
            Band {
                origin: (4, 0),
                height: 2 * (cell - 4),
                rows: 2,
                cell,
                pitch: cell - 4,
                crop: 2,
            },
        ] {
            let origin = (0, band.height as i32 - (band.rows * band.cell) as i32);
            let frame = Frame {
                origin,
                band: Some(band),
                ..Default::default()
            };
            let text = window.draw(renderer, frame);
            let shown = window.draw(
                renderer,
                Frame {
                    pictures: &[picture(&pixels, size, (80, 0))],
                    ..frame
                },
            );
            for y in 0..TARGET.1 {
                // The row of the picture that is here, and how far the grid is to the right.
                let in_band = y.checked_sub(band.origin.1 as u32).and_then(|y| {
                    let row = y / band.pitch;
                    (row < band.rows)
                        .then(|| (row * cell + band.crop + y % band.pitch, band.origin.0))
                });
                let below = (y >= band.height).then(|| ((y as i32 - origin.1) as u32, origin.0));
                let here = in_band.or(below).filter(|(row, _)| *row < size.1);
                for x in 0..TARGET.0 {
                    let column = here.and_then(|(row, shift)| {
                        let column = x as i32 - shift - 80;
                        (0..size.0 as i32)
                            .contains(&column)
                            .then_some((column, row))
                    });
                    let expected = match column {
                        Some((column, row)) => [column as u8, row as u8, 0x5a, 0xff],
                        None => pixel(&text, x, y),
                    };
                    assert_eq!(pixel(&shown, x, y), expected, "({x}, {y}) with {band:?}");
                }
            }
        }
    });
}

#[test]
fn a_picture_is_over_the_cells_and_under_what_the_window_puts_over_them() {
    use crate::render::scene::{notice_scene, Margins, Notice};
    with_renderer(|renderer| {
        let mut window = Window::new();
        let notice = notice_scene(
            Notice::Text("Could not switch"),
            &mut window.cache,
            TARGET,
            (0, 0),
            Margins::default(),
        );
        let panel = notice.rects[0];
        let whole = vec![COLOR; (TARGET.0 * TARGET.1) as usize];
        let pictures = [picture(&whole, TARGET, (0, 0))];
        // A pane with its own text size, which is drawn after the base grid.
        let compact = CompactPaneScene::new();
        let pass = PanePass {
            atlases: vec![compact.compact.atlases()],
            layers: vec![PaneLayer {
                atlas: 0,
                rows: &[],
                fill: vec![Rect {
                    x: 0,
                    y: 0,
                    width: TARGET.0,
                    height: TARGET.1,
                    color: [200, 0, 0],
                }],
                origin: (0, 0),
                lines: vec![],
                regions: vec![rect(0, 0, TARGET.0 as i32, TARGET.1 as i32)],
                bar: None,
            }],
        };
        let plain = Frame {
            panes: Some(&pass),
            pictures: &pictures,
            ..Default::default()
        };
        let shown = window.draw(renderer, plain);
        assert!(shown.as_chunks::<4>().0.iter().all(|at| *at == DRAWN));
        for frame in [
            Frame {
                notice: Some(&notice),
                ..plain
            },
            Frame {
                splash: Some(&notice),
                ..plain
            },
        ] {
            let shown = window.draw(renderer, frame);
            let inside = pixel(&shown, (panel.x + 1) as u32, (panel.y + 1) as u32);
            assert_eq!(inside, [35, 29, 23, 255]);
        }
        let outline = crate::render::scene::RowScene {
            rects: vec![Rect {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
                color: [0, 200, 0],
            }],
            ..Default::default()
        };
        let shown = window.draw(
            renderer,
            Frame {
                focus: Some(&outline),
                ..plain
            },
        );
        assert_ne!(pixel(&shown, 5, 5), DRAWN);
        assert_eq!(pixel(&shown, 20, 20), DRAWN);
    });
}

#[test]
#[expect(
    unsafe_code,
    reason = "only this test asks GL whether a texture exists"
)]
fn a_picture_has_one_texture_until_its_app_is_not_drawn() {
    with_renderer(|renderer| {
        let window = Window::new();
        let text = window.pictures(renderer, &[]);
        let texture = |renderer: &Renderer, source: u64| renderer.pictures[&source].texture;
        let (first, second) = (vec![COLOR; 32 * 16], vec![0xff_dc_10_78; 32 * 16]);
        let size = (32, 16);
        window.pictures(renderer, &[picture(&first, size, (0, 0))]);
        let kept = texture(renderer, 1);
        // The same picture elsewhere, which is not sent to the GPU again.
        let moved = window.pictures(renderer, &[picture(&second, size, (40, 0))]);
        assert_eq!(pixel(&moved, 40, 0), DRAWN);
        assert_eq!(pixel(&moved, 0, 0), pixel(&text, 0, 0));
        // The next one.
        let next = |revision| PanePicture {
            revision,
            ..picture(&second, size, (0, 0))
        };
        let other = || PanePicture {
            source: 2,
            ..picture(&first, size, (100, 0))
        };
        let shown = window.pictures(renderer, &[next(2), other()]);
        assert_eq!(pixel(&shown, 0, 0), [0xdc, 0x10, 0x78, 0xff]);
        assert_eq!(pixel(&shown, 100, 0), DRAWN);
        assert_eq!(texture(renderer, 1), kept);
        // Another size.
        let larger = vec![COLOR; 64 * 16];
        let larger = PanePicture {
            revision: 3,
            ..picture(&larger, (64, 16), (0, 0))
        };
        let shown = window.pictures(renderer, &[larger, other()]);
        assert_eq!(pixel(&shown, 63, 15), DRAWN);
        assert_eq!(renderer.pictures.len(), 2);

        let gone = texture(renderer, 1).unwrap();
        window.pictures(renderer, &[other()]);
        assert_eq!(renderer.pictures.len(), 1);
        // SAFETY: the context is current, and the call only takes a name.
        assert!(!unsafe { renderer.gl.raw().is_texture(gone) });
        assert_eq!(window.pictures(renderer, &[]), text);
        assert!(renderer.pictures.is_empty());
        // It comes back with the picture that it had.
        let shown = window.pictures(renderer, &[next(2)]);
        assert_eq!(pixel(&shown, 0, 0), [0xdc, 0x10, 0x78, 0xff]);
    });
}

#[test]
fn a_picture_that_no_texture_can_hold_leaves_the_text() {
    with_renderer(|renderer| {
        let window = Window::new();
        let text = window.pictures(renderer, &[]);
        let width = renderer.gl.max_texture_size() as u32 + 1;
        let pixels = vec![COLOR; width as usize];
        let wide = || picture(&pixels, (width, 1), (0, 0));
        assert_eq!(window.pictures(renderer, &[wide()]), text);
        // The next one of this size is not tried.
        let next = PanePicture {
            revision: 2,
            ..wide()
        };
        assert_eq!(window.pictures(renderer, &[next]), text);
        let fits = PanePicture {
            revision: 3,
            ..picture(&pixels, (64, 1), (0, 0))
        };
        assert_eq!(pixel(&window.pictures(renderer, &[fits]), 63, 0), DRAWN);
    });
}
