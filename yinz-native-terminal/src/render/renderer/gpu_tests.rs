//! Pixel regressions use headless EGL devices on Linux.
use super::*;
use crate::render::atlas::GlyphAtlas;
use crate::render::scene::test_helpers::Scene;
use crate::text::font::CellChange;
use anyhow::anyhow;
use glow::HasContext;
use glutin::prelude::*;
use std::num::NonZeroU32;

#[path = "../unit/image_texture_tests.rs"]
mod image_texture_tests;
#[path = "../unit/picture_tests.rs"]
mod picture_tests;

fn first_usable_device<T>(attempts: impl Iterator<Item = Result<T>>) -> T {
    let mut failures = Vec::new();
    for (index, attempt) in attempts.enumerate() {
        match attempt {
            Ok(value) => return value,
            Err(error) => failures.push(format!("EGL device {index}: {error:#}")),
        }
    }
    assert!(!failures.is_empty(), "No EGL devices enumerated");
    panic!("No usable EGL device:\n{}", failures.join("\n"));
}

#[expect(
    unsafe_code,
    reason = "glutin marks these calls unsafe for the sake of native windows, which are not used here"
)]
pub(crate) fn with_renderer(test: impl FnOnce(&mut Renderer)) {
    use anyhow::Context;
    use glutin::api::egl::{device::Device, display::Display};

    let devices = Device::query_devices().expect("enumerate EGL devices");
    let (display, context, _surface) = first_usable_device(devices.map(|device| {
        // SAFETY: there is no native display handle that could be invalid.
        let display = unsafe { Display::with_device(&device, None) }
            .with_context(|| format!("initialize display ({:?})", device.name()))?;
        let template = glutin::config::ConfigTemplateBuilder::new()
            .with_surface_type(glutin::config::ConfigSurfaceTypes::PBUFFER)
            .with_api(glutin::config::Api::GLES3)
            .build();
        // SAFETY: the template has no native window.
        let config = unsafe { display.find_configs(template) }
            .context("query EGL configs")?
            .next()
            .context("no GLES 3 pbuffer config")?;
        let attributes = glutin::context::ContextAttributesBuilder::new()
            .with_context_api(glutin::context::ContextApi::Gles(Some(
                glutin::context::Version::new(3, 0),
            )))
            .build(None);
        // SAFETY: the attributes have no native window.
        let context = unsafe { display.create_context(&config, &attributes) }
            .context("create GLES 3 context")?;
        let attributes =
            glutin::surface::SurfaceAttributesBuilder::<glutin::surface::PbufferSurface>::new()
                .build(NonZeroU32::new(768).unwrap(), NonZeroU32::new(384).unwrap());
        // SAFETY: glutin documents this call as safe in general.
        let surface = unsafe { display.create_pbuffer_surface(&config, &attributes) }
            .context("create pbuffer")?;
        let context = context
            .make_current(&surface)
            .context("make context current")?;
        Ok((display, context, surface))
    }));
    // SAFETY: this display created the context that is now current, so these are the addresses of
    // its functions.
    let gl = unsafe {
        glow::Context::from_loader_function(|name| {
            display.get_proc_address(&std::ffi::CString::new(name).unwrap())
        })
    };
    // SAFETY: nothing has used the new context yet. It stays current on this thread until after
    // the renderer is dropped below.
    let gl = unsafe { Gl::new(gl) };
    let mut renderer = Renderer::new(gl).unwrap();
    test(&mut renderer);
    drop(renderer);
    drop(context);
}

#[test]
fn device_selection_stops_at_first_success() {
    for usable in [0, 1] {
        let selected = first_usable_device((0..3).map(|index| {
            assert!(index <= usable);
            if index == usable {
                Ok(index)
            } else {
                Err(anyhow!("display unavailable"))
            }
        }));
        assert_eq!(selected, usable);
    }
}

#[test]
#[should_panic(expected = "EGL device 0: display unavailable\nEGL device 1: no config")]
fn device_selection_reports_all_failures() {
    first_usable_device::<()>(
        [
            Err(anyhow!("display unavailable")),
            Err(anyhow!("no config")),
        ]
        .into_iter(),
    );
}

fn scene(z: i32, color: [u8; 4]) -> Scene {
    Scene {
        width: 2,
        height: 1,
        clear: [0; 3],
        rects: vec![crate::render::scene::Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            color: [0, 255, 0],
        }],
        glyphs: vec![],
        color_glyphs: vec![],
        images: vec![ImageQuad {
            key: ImageKey::Kitty(1),
            revision: 1,
            x: 0,
            y: 0,
            width: 2,
            height: 1,
            source_x: 0,
            source_y: 0,
            z,
            image: std::rc::Rc::new(crate::emulation::kitty::Image {
                width: 2,
                height: 1,
                pixels: color.repeat(2),
            }),
        }],
        resident_images: vec![ImageKey::Kitty(1)],
    }
}

fn pixels(renderer: &mut Renderer, scene: &Scene) -> Vec<u8> {
    let mask = GlyphAtlas::new(1);
    let color = GlyphAtlas::new(4);
    renderer.draw(
        scene,
        Atlases {
            mask: &mask,
            color: &color,
        },
        (2, 1),
    );
    renderer.gl.read_pixels((2, 1))
}

#[test]
fn kitty_depth_threshold_covers_only_deep_images_with_cell_backgrounds() {
    // https://sw.kovidgoyal.net/kitty/graphics-protocol/#controlling-displayed-image-layout
    // "Negative z-index values below INT32_MIN/2 (-1,073,741,824) will be drawn under cells
    // with non-default background colors."
    with_renderer(|renderer| {
        for z in [i32::MIN, -1073741825, -1073741824, -1073741823, -1, 0, 1] {
            let actual = pixels(renderer, &scene(z, [255, 0, 0, 255]));
            let covered = if z < -1073741824 {
                [0, 255, 0, 255]
            } else {
                [255, 0, 0, 255]
            };
            assert_eq!(&actual[..4], &covered, "z={z}");
            assert_eq!(&actual[4..], &[255, 0, 0, 255], "default background, z={z}");
        }
    });
}

#[test]
fn reconnect_uploads_new_pixels_for_reused_image_identity_and_revision() {
    with_renderer(|renderer| {
        let old = scene(0, [255, 0, 0, 255]);
        assert_eq!(&pixels(renderer, &old)[4..], &[255, 0, 0, 255]);
        renderer.clear_images();
        assert_eq!(renderer.image_textures(), 0);
        assert!(renderer.image_batches.is_empty());
        let new = scene(0, [0, 0, 255, 255]);
        assert_eq!(&pixels(renderer, &new)[4..], &[0, 0, 255, 255]);
    });
}

fn font_state() -> crate::emulation::terminal::TerminalState {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ATTR_BOLD, ATTR_ITALIC};
    Painter::state(5, 24, |painter| {
        for (row, attrs) in [0, ATTR_BOLD, ATTR_ITALIC, ATTR_BOLD | ATTR_ITALIC]
            .into_iter()
            .enumerate()
        {
            painter.styled(row, 0, "Ag -> fi", |cell| cell.attrs |= attrs);
            painter.wide_styled(row, 10, '☀', |cell| cell.attrs |= attrs);
            painter.cluster_styled(row, 14, "e\u{301}", 1, |cell| cell.attrs |= attrs);
        }
        painter.wide(4, 0, '中');
        painter.wide(4, 3, '😀');
    })
}

fn fixture_cache(options: &crate::text::font::FontOptions) -> crate::render::atlas::GlyphCache {
    use crate::text::{discovery::Discovery, font::FontStack};
    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let discovery = Discovery::synthetic(&fonts)
        .expect("required font GPU tests need fixture discovery/libfontconfig");
    crate::render::atlas::GlyphCache::new(FontStack::build_with(options, Some(discovery)).unwrap())
}

fn font_pixels(
    renderer: &mut Renderer,
    retained: &mut RetainedScene,
    state: &crate::emulation::terminal::TerminalState,
    cache: &mut crate::render::atlas::GlyphCache,
) -> Vec<u8> {
    use crate::emulation::color::Paints;
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
    retained.refresh(
        SceneInputs {
            state,
            phase: BlinkPhase::On,
            paints: &Paints::default(),
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        cache,
    );
    draw_and_read(renderer, retained, cache.atlases(), (768, 384))
}

fn draw_and_read(
    renderer: &mut Renderer,
    retained: &RetainedScene,
    atlases: Atlases<'_>,
    target: (u32, u32),
) -> Vec<u8> {
    renderer.draw_retained(retained, atlases, target, Frame::default());
    read_framebuffer(renderer)
}

fn read_framebuffer(renderer: &Renderer) -> Vec<u8> {
    read_target(renderer, (768, 384))
}

pub(crate) fn read_target(renderer: &Renderer, size: (u32, u32)) -> Vec<u8> {
    renderer.gl.read_pixels(size)
}

#[test]
fn a_swipe_shows_both_frames_side_by_side_and_leaves_the_next_draw_alone() {
    use crate::testing::painter::Painter;
    use crate::text::font::FontOptions;

    with_renderer(|renderer| {
        let size = (768, 384);
        let mut cache = fixture_cache(&FontOptions::default());
        let states = ["old session", "new session"]
            .map(|text| Painter::state(5, 48, |p| p.text(1, 0, text)));
        let mut scenes = [RetainedScene::new(), RetainedScene::new()];
        // Drawn into the window itself, for comparison.
        let [old, new] =
            std::array::from_fn(|i| font_pixels(renderer, &mut scenes[i], &states[i], &mut cache));
        assert_ne!(old, new);

        renderer.begin_swipe(size).unwrap();
        assert!(renderer.swipe_fits(size) && !renderer.swipe_fits((size.0, size.1 + 1)));
        for (scene, side) in scenes
            .iter()
            .zip([SwipeSide::Outgoing, SwipeSide::Incoming])
        {
            renderer.draw_into(Some(side));
            renderer.draw_retained(scene, cache.atlases(), size, Frame::default());
            renderer.draw_into(None);
        }
        for (outgoing, incoming) in [(0, 768), (-300, 468), (300, -468), (-768, 0)] {
            renderer.draw_swipe(outgoing, incoming);
            let shown = read_framebuffer(renderer);
            for y in 0..384 {
                for x in 0..768 {
                    let within = |left: i32| (left..left + 768).contains(&(x as i32));
                    let (frame, left) = if within(outgoing) {
                        (&old, outgoing)
                    } else {
                        (&new, incoming)
                    };
                    let expected =
                        baseline_offset_atlas_retry_pixel(frame, (x as i32 - left) as u32, y);
                    assert_eq!(
                        baseline_offset_atlas_retry_pixel(&shown, x, y),
                        expected,
                        "({x}, {y}) with the old frame at {outgoing}"
                    );
                }
            }
        }
        renderer.end_swipe();
        assert!(!renderer.swipe_fits(size));
        assert_eq!(
            draw_and_read(renderer, &scenes[1], cache.atlases(), size),
            new
        );
        assert_eq!(renderer.gl.error(), glow::NO_ERROR);
    });
}

#[test]
fn native_switch_notice_draws_and_dismisses_over_source_content() {
    use crate::emulation::selection::Selection;
    use crate::render::scene::{notice_scene, Notice};
    use crate::testing::painter::{residency, Painter, Place};
    use crate::text::font::FontOptions;

    with_renderer(|renderer| {
        let original = [0, 255, 0, 255];
        let state = Painter::state(5, 48, |p| {
            p.text(0, 4, "source content");
            p.graphics(&[
                residency(1, 8, 8, original),
                Place::of(1, 8, 8).depth(1).record(),
            ]);
        });
        let selection = Selection::at(0, 4).extended_to(0, 9);
        let copied = selection.text(state.screen());
        let mut cache = fixture_cache(&FontOptions::default());
        let mut retained = RetainedScene::new();
        retained.set_selection(Some(selection));
        let baseline = font_pixels(renderer, &mut retained, &state, &mut cache);
        assert_eq!(baseline_offset_atlas_retry_pixel(&baseline, 1, 1), original);
        let target = (768, 384);
        let notice = notice_scene(
            Notice::Text(
                "Could not switch to destination. Esc dismisses.\nFix /work/layout.swap.kdl and retry.",
            ),
            &mut cache,
            target,
            (0, 0),
            crate::render::scene::Margins::default(),
        );
        assert!(!notice.glyphs.is_empty());
        renderer.draw_retained(
            &retained,
            cache.atlases(),
            target,
            Frame {
                notice: Some(&notice),
                ..Default::default()
            },
        );
        let shown = read_framebuffer(renderer);
        assert_eq!(
            baseline_offset_atlas_retry_pixel(&shown, 1, 1),
            [35, 29, 23, 255]
        );
        let panel = notice.rects[0];
        let text_ink = (2..panel.height - 2).any(|y| {
            (2..panel.width - 2).any(|x| {
                let [r, _, _, _] = baseline_offset_atlas_retry_pixel(&shown, x, y);
                r > 100
            })
        });
        assert!(text_ink, "the notice panel must contain visible text ink");
        assert_eq!(selection.text(state.screen()), copied);
        assert_eq!(
            draw_and_read(renderer, &retained, cache.atlases(), target),
            baseline
        );
    });
}

#[test]
fn native_switch_pending_notice_draws_and_clears_over_source_content() {
    use crate::emulation::selection::Selection;
    use crate::render::scene::{notice_scene, NamedSession, Notice};
    use crate::testing::painter::{residency, Painter, Place};
    use crate::text::font::FontOptions;

    with_renderer(|renderer| {
        let original = [0, 255, 0, 255];
        let state = Painter::state(5, 48, |p| {
            p.text(0, 4, "source content");
            p.graphics(&[
                residency(1, 8, 8, original),
                Place::of(1, 8, 8).depth(1).record(),
            ]);
        });
        let selection = Selection::at(0, 4).extended_to(0, 9);
        let copied = selection.text(state.screen());
        let mut cache = fixture_cache(&FontOptions::default());
        let mut retained = RetainedScene::new();
        retained.set_selection(Some(selection));
        let mut baseline = font_pixels(renderer, &mut retained, &state, &mut cache);
        let metrics = cache.metrics();
        let inset = metrics.stroke.max(2);
        let height = 384;
        let columns = |columns: u32| columns * metrics.width + 2 * inset;
        // With the host the first line takes 33 columns and the second 26. Without it they take 25
        // and 18.
        let host = Some("box\u{2028}1");
        for (host, width, expected) in [
            (
                None,
                768,
                "Esc cancels\nOpening: 中AB destination\nInput: source room",
            ),
            (None, columns(12), "Esc cancels\nOpening: 中A\nInput: sourc"),
            (None, columns(8), "Esc\nOpening:\nInput: s"),
            (
                host,
                columns(33),
                "Esc cancels\nOpening: box 1 / 中AB destination\nInput: box 1 / source room",
            ),
            (
                host,
                columns(32),
                "Esc cancels\nOpening: 中AB destination\nInput: box 1 / source room",
            ),
            (
                host,
                columns(26),
                "Esc cancels\nOpening: 中AB destination\nInput: box 1 / source room",
            ),
            (
                host,
                columns(25),
                "Esc cancels\nOpening: 中AB destination\nInput: source room",
            ),
            (
                host,
                columns(24),
                "Esc cancels\nOpening: 中AB destinatio\nInput: source room",
            ),
        ] {
            let target = (width, height);
            if width != 768 {
                baseline = draw_and_read(renderer, &retained, cache.atlases(), target);
            }
            assert_eq!(baseline_offset_atlas_retry_pixel(&baseline, 1, 1), original);
            let notice = notice_scene(
                Notice::Pending {
                    destination: NamedSession {
                        host,
                        session: "中AB\ndestination",
                    },
                    input_source: Some(NamedSession {
                        host,
                        session: "source\u{2028}room",
                    }),
                },
                &mut cache,
                target,
                (0, 0),
                crate::render::scene::Margins::default(),
            );
            assert_eq!(
                notice,
                notice_scene(
                    Notice::Text(expected),
                    &mut cache,
                    target,
                    (0, 0),
                    crate::render::scene::Margins::default()
                )
            );
            renderer.draw_retained(
                &retained,
                cache.atlases(),
                target,
                Frame {
                    notice: Some(&notice),
                    ..Default::default()
                },
            );
            let shown = read_framebuffer(renderer);
            assert_eq!(
                baseline_offset_atlas_retry_pixel(&shown, 1, 1),
                [35, 29, 23, 255]
            );
            let panel = notice.rects[0];
            assert_eq!(panel.height, 3 * metrics.height + 2 * inset);
            assert!(panel.width <= width);
            for row in 0..3 {
                let top = inset + row * metrics.height;
                assert!(
                    (top..top + metrics.height).any(|y| {
                        (inset..panel.width - inset)
                            .any(|x| baseline_offset_atlas_retry_pixel(&shown, x, y)[0] > 100)
                    }),
                    "pending line {row} has no visible text at width {width}"
                );
            }
            assert_eq!(selection.text(state.screen()), copied);
            assert_eq!(
                draw_and_read(renderer, &retained, cache.atlases(), target),
                baseline
            );
        }
    });
}

#[test]
fn font_faces_draw_four_styles_weights_cjk_and_color_emoji() {
    use yinz_types::input::native_terminal::TerminalConfig;
    let settings = TerminalConfig {
        font_family: Some("Iosevka Term".into()),
        font_bold: Some("Iosevka Term".into()),
        font_italic: Some("Iosevka Term".into()),
        font_bold_italic: Some("Iosevka Term".into()),
        ..Default::default()
    };
    let options = crate::window::effective_font_options(&settings, 1.0, 1.0);
    let mut cache = fixture_cache(&options);
    let mut retained = RetainedScene::new();
    let state = font_state();
    with_renderer(|renderer| {
        let pixels = font_pixels(renderer, &mut retained, &state, &mut cache);
        let metrics = cache.metrics();
        let row_pixels = |row: usize| -> Vec<u8> {
            // GL readback is bottom-up. Compare the same glyphs in each style.
            let mut ink = Vec::new();
            for y in row * metrics.height as usize..(row + 1) * metrics.height as usize {
                let offset = ((383 - y) * 768) * 4;
                ink.extend_from_slice(&pixels[offset..offset + metrics.width as usize * 8 * 4]);
            }
            assert!(
                ink.as_chunks::<4>().0.iter().any(|p| p[0] != 0),
                "row {row} has no glyph pixels"
            );
            ink
        };
        let mut cjk_ink = false;
        for y in 4 * metrics.height as usize..5 * metrics.height as usize {
            let offset = (383 - y) * 768 * 4;
            cjk_ink |= pixels[offset..offset + metrics.width as usize * 2 * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0] != 0);
        }
        assert!(cjk_ink, "CJK fallback has no GPU pixels");
        let rows: Vec<_> = (0..4).map(row_pixels).collect();
        for a in 0..4 {
            for b in a + 1..4 {
                assert_ne!(rows[a], rows[b], "styles {a}/{b}");
            }
        }
        assert!(
            row_pixels(4)
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] != p[1] || p[1] != p[2]),
            "emoji lost its color"
        );
    });
}

#[test]
fn font_faces_live_changes_match_fresh_gpu_draws_and_preserve_selection() {
    use crate::emulation::selection::Selection;
    use yinz_types::input::native_terminal::TerminalConfig;
    let initial = TerminalConfig {
        font_family: Some("Iosevka Term".into()),
        ..Default::default()
    };
    let mut variants = Vec::new();
    for style in 0..4 {
        let mut settings = initial.clone();
        let family = Some(
            if style == 0 {
                "Noto Sans Mono CJK SC"
            } else {
                "Noto Color Emoji"
            }
            .into(),
        );
        match style {
            0 => settings.font_family = family,
            1 => settings.font_bold = family,
            2 => settings.font_italic = family,
            _ => settings.font_bold_italic = family,
        }
        variants.push(crate::window::effective_font_options(&settings, 1.0, 1.0));
    }
    variants.push(crate::window::effective_font_options(
        &TerminalConfig {
            font_weight: Some(700),
            ..initial.clone()
        },
        1.0,
        1.0,
    ));
    variants.push(crate::window::effective_font_options(&initial, 1.5, 1.0));
    variants.push(crate::window::effective_font_options(&initial, 1.0, 2.0));
    let state = font_state();
    let selection = Selection::at(0, 0).extended_to(0, 1);
    assert_eq!(selection.text(state.screen()), "Ag");
    let mut outputs = Vec::new();
    with_renderer(|renderer| {
        let mut active = crate::window::effective_font_options(&initial, 1.0, 1.0);
        let mut cache = fixture_cache(&active);
        let mut retained = RetainedScene::new();
        retained.set_selection(Some(selection));
        let initial_pixels = font_pixels(renderer, &mut retained, &state, &mut cache);
        // A second draw consumes the warmed shaping/glyph/atlas/retained state.
        assert_eq!(
            font_pixels(renderer, &mut retained, &state, &mut cache),
            initial_pixels
        );
        for requested in &variants {
            let generation = cache.generation();
            let old_atlas = cache.atlases().mask.stamp();
            let replacement = fixture_cache(requested);
            crate::window::apply_fonts(
                &mut active,
                &mut cache,
                &mut retained,
                requested.clone(),
                crate::window::FontUpdate::Replacement(Box::new(replacement)),
            );
            assert_ne!(cache.generation(), generation);
            assert_ne!(cache.atlases().mask.stamp(), old_atlas);
            let pixels = font_pixels(renderer, &mut retained, &state, &mut cache);
            assert!(
                pixels != initial_pixels,
                "change did not affect GPU ink: {requested:?}"
            );
            assert_eq!(selection.text(state.screen()), "Ag");
            outputs.push(pixels);
        }
    });
    for (options, expected) in variants.iter().zip(outputs) {
        with_renderer(|renderer| {
            let mut cache = fixture_cache(options);
            let mut retained = RetainedScene::new();
            retained.set_selection(Some(selection));
            assert!(
                font_pixels(renderer, &mut retained, &state, &mut cache) == expected,
                "live font replacement left stale GPU pixels for {options:?}"
            );
        });
    }
}

#[test]
fn font_faces_resize_repaint_reanchors_copy_and_gpu_highlight() {
    resize_repaint_reanchors_copy_and_gpu_highlight(false);
}

#[test]
fn cell_metrics_resize_repaint_reanchors_copy_and_gpu_highlight() {
    resize_repaint_reanchors_copy_and_gpu_highlight(true);
}

fn resize_repaint_reanchors_copy_and_gpu_highlight(cell_metrics: bool) {
    use crate::emulation::selection::{LocalSelection, Selection};
    use crate::testing::painter::Painter;
    use yinz_types::input::native_terminal::TerminalConfig;
    let settings = TerminalConfig::default();
    let initial = crate::window::effective_font_options(&settings, 1.0, 1.0);
    let requested = if cell_metrics {
        crate::window::effective_font_options(
            &TerminalConfig {
                cell_width: Some(4.0 / 3.0),
                line_height: Some(1.25),
                ..settings
            },
            1.0,
            1.0,
        )
    } else {
        crate::window::effective_font_options(&settings, 1.2, 1.0)
    };
    let text = format!("{}distinctive ABCD suffix", "x".repeat(58));
    let old_frame = Painter::frame(5, 80, |p| {
        p.full_repaint();
        p.text(0, 0, &text[..80]);
        p.text(1, 0, &text[80..]);
        p.wide(3, 0, '中');
        p.wide(4, 0, '😀');
    });
    let resized_frame = Painter::frame(5, 60, |p| {
        p.full_repaint();
        p.text(0, 0, &text[..60]);
        p.text(1, 0, &text[60..]);
        p.wide(3, 0, '中');
        p.wide(4, 0, '😀');
    });
    let mut state = crate::emulation::terminal::TerminalState::new(5, 80);
    let mut selection = LocalSelection::default();
    selection.apply_frame(&mut state, &old_frame).unwrap();
    selection.start(&state, 0, 70);
    selection.extend(0, 73);
    let expected_range = Selection::at(1, 10).extended_to(1, 13);
    with_renderer(|renderer| {
        let mut active = initial.clone();
        let mut cache = fixture_cache(&active);
        let mut retained = RetainedScene::new();
        retained.set_selection(selection.range());
        let warmed = font_pixels(renderer, &mut retained, &state, &mut cache);
        assert_eq!(
            font_pixels(renderer, &mut retained, &state, &mut cache),
            warmed
        );
        let update = if cell_metrics {
            crate::window::prepare_fonts(&active, &requested).unwrap()
        } else {
            crate::window::FontUpdate::Replacement(Box::new(fixture_cache(&requested)))
        };
        crate::window::apply_fonts(
            &mut active,
            &mut cache,
            &mut retained,
            requested.clone(),
            update,
        );
        selection.resizing(&state, 5, 60);
        let applied = selection.apply_frame(&mut state, &old_frame).unwrap();
        retained.mark(&applied.damage);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("ABCD"));
        let applied = selection.apply_frame(&mut state, &resized_frame).unwrap();
        retained.mark(&applied.damage);
        assert_eq!(selection.range(), Some(expected_range));
        assert_eq!(selection.text(state.screen()).as_deref(), Some("ABCD"));
        retained.set_selection(selection.range());
        let live = font_pixels(renderer, &mut retained, &state, &mut cache);
        let mut fresh_cache = fixture_cache(&requested);
        let mut fresh = RetainedScene::new();
        fresh.set_selection(Some(expected_range));
        assert_eq!(
            font_pixels(renderer, &mut fresh, &state, &mut fresh_cache),
            live
        );
        fresh.set_selection(None);
        let unselected = font_pixels(renderer, &mut fresh, &state, &mut fresh_cache);
        let metrics = cache.metrics();
        let mut highlighted_pixels = 0;
        for y in 0..384 {
            for x in 0..768 {
                let offset = ((383 - y) * 768 + x) * 4;
                if live[offset..offset + 4] != unselected[offset..offset + 4] {
                    // Only the independently asserted relocated range may change.
                    // In particular the old row-0/right-edge highlight is gone.
                    assert!((metrics.height as usize..2 * metrics.height as usize).contains(&y));
                    assert!((10 * metrics.width as usize..14 * metrics.width as usize).contains(&x));
                    highlighted_pixels += 1;
                }
            }
        }
        assert!(
            highlighted_pixels > 0,
            "relocated highlight has no GPU pixels"
        );
        let generation = cache.generation();
        let atlas = cache.atlases().mask.stamp();
        let overwrite = Painter::frame(5, 60, |p| p.text(1, 10, "WXYZ"));
        let applied = selection.apply_frame(&mut state, &overwrite).unwrap();
        retained.mark(&applied.damage);
        assert_eq!(expected_range.text(state.screen()), "WXYZ");
        assert_eq!(selection.range(), None);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("ABCD"));
        retained.set_selection(selection.range());
        let updated = font_pixels(renderer, &mut retained, &state, &mut cache);
        let mut unselected_cache = fixture_cache(&requested);
        let mut unselected_scene = RetainedScene::new();
        assert_eq!(
            updated,
            font_pixels(
                renderer,
                &mut unselected_scene,
                &state,
                &mut unselected_cache
            )
        );
        assert_eq!(cache.generation(), generation);
        // New letters append glyphs (and advance revision) in the same atlas.
        assert_eq!(cache.atlases().mask.stamp().identity, atlas.identity);
    });
}

#[test]
fn font_faces_new_selection_during_resize_reanchors_copy_and_gpu_highlight() {
    use crate::emulation::selection::{LocalSelection, Selection};
    use crate::testing::painter::Painter;
    use yinz_types::input::native_terminal::TerminalConfig;
    let initial = crate::window::effective_font_options(&TerminalConfig::default(), 1.0, 1.0);
    let requested = crate::window::effective_font_options(&TerminalConfig::default(), 1.2, 1.0);
    let text = format!(
        "{}ABCD{}WXYZ{}",
        "x".repeat(70),
        "y".repeat(16),
        "z".repeat(46)
    );
    let frame = |cols| {
        Painter::frame(5, cols, |p| {
            p.full_repaint();
            for (row, chunk) in text.as_bytes().chunks(cols).enumerate() {
                p.text(row, 0, std::str::from_utf8(chunk).unwrap());
            }
            p.wide(3, 0, '中');
            p.wide(4, 0, '😀');
        })
    };
    let old_frame = frame(80);
    let resized_frame = frame(60);
    let mut state = crate::emulation::terminal::TerminalState::new(5, 80);
    let mut selection = LocalSelection::default();
    selection.apply_frame(&mut state, &old_frame).unwrap();
    selection.start(&state, 0, 70);
    selection.extend(0, 73);
    let old_range = Selection::at(1, 10).extended_to(1, 13);
    let expected = Selection::at(1, 30).extended_to(1, 33);
    with_renderer(|renderer| {
        let mut active = initial.clone();
        let mut cache = fixture_cache(&active);
        let mut retained = RetainedScene::new();
        retained.set_selection(selection.range());
        let warmed = font_pixels(renderer, &mut retained, &state, &mut cache);
        assert_eq!(
            font_pixels(renderer, &mut retained, &state, &mut cache),
            warmed
        );
        let replacement = fixture_cache(&requested);
        crate::window::apply_fonts(
            &mut active,
            &mut cache,
            &mut retained,
            requested.clone(),
            crate::window::FontUpdate::Replacement(Box::new(replacement)),
        );
        selection.resizing(&state, 5, 60);
        // This press cancels ABCD while the old grid is still displayed.
        selection.start(&state, 1, 10);
        selection.extend(1, 13);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("WXYZ"));
        let applied = selection.apply_frame(&mut state, &old_frame).unwrap();
        retained.mark(&applied.damage);
        retained.set_selection(selection.range());
        font_pixels(renderer, &mut retained, &state, &mut cache);
        assert_eq!(selection.range(), Some(old_range));
        assert_eq!(selection.text(state.screen()).as_deref(), Some("WXYZ"));
        let applied = selection.apply_frame(&mut state, &resized_frame).unwrap();
        retained.mark(&applied.damage);
        assert_eq!(old_range.text(state.screen()), "ABCD");
        assert_eq!(expected.text(state.screen()), "WXYZ");
        assert_eq!(selection.range(), Some(expected));
        assert_eq!(selection.text(state.screen()).as_deref(), Some("WXYZ"));
        retained.set_selection(selection.range());
        let live = font_pixels(renderer, &mut retained, &state, &mut cache);
        let mut fresh_cache = fixture_cache(&requested);
        let mut fresh = RetainedScene::new();
        fresh.set_selection(Some(expected));
        assert_eq!(
            live,
            font_pixels(renderer, &mut fresh, &state, &mut fresh_cache)
        );
        fresh.set_selection(None);
        let unselected = font_pixels(renderer, &mut fresh, &state, &mut fresh_cache);
        let metrics = cache.metrics();
        assert!(34 * metrics.width <= 768 && 2 * metrics.height <= 384);
        let mut highlighted = 0;
        for y in 0..384 {
            for x in 0..768 {
                let offset = ((383 - y) * 768 + x) * 4;
                if live[offset..offset + 4] != unselected[offset..offset + 4] {
                    assert!((metrics.height as usize..2 * metrics.height as usize).contains(&y));
                    assert!((30 * metrics.width as usize..34 * metrics.width as usize).contains(&x));
                    highlighted += 1;
                }
            }
        }
        assert!(
            highlighted > 0,
            "new selection must have visible relocated pixels"
        );
        let generation = cache.generation();
        let atlas = cache.atlases().mask.stamp();
        let overwrite = Painter::frame(5, 60, |p| p.text(1, 30, "gone"));
        let applied = selection.apply_frame(&mut state, &overwrite).unwrap();
        retained.mark(&applied.damage);
        assert_eq!(expected.text(state.screen()), "gone");
        assert_eq!(selection.range(), None);
        assert_eq!(selection.text(state.screen()).as_deref(), Some("WXYZ"));
        retained.set_selection(selection.range());
        let updated = font_pixels(renderer, &mut retained, &state, &mut cache);
        let mut unselected_cache = fixture_cache(&requested);
        let mut unselected_scene = RetainedScene::new();
        assert_eq!(
            updated,
            font_pixels(
                renderer,
                &mut unselected_scene,
                &state,
                &mut unselected_cache
            )
        );
        assert_eq!(cache.generation(), generation);
        assert_eq!(cache.atlases().mask.stamp().identity, atlas.identity);
    });
}

#[test]
fn ligatures_live_toggles_match_fresh_pixels_and_preserve_copy_cursor_and_cells() {
    use crate::emulation::screen_buffer::CursorShape;
    use crate::emulation::selection::LocalSelection;
    use crate::render::atlas::GlyphCache;
    use crate::testing::painter::Painter;
    use crate::window::{apply_fonts, effective_font_options, prepare_fonts, FontUpdate};
    use yinz_types::input::native_terminal::TerminalConfig;
    // Two cursor positions exercise interruption and reformation of the run.
    for cursor_col in [4, 10] {
        let mut state = font_state();
        Painter::apply(&mut state, |p| p.cursor(0, cursor_col, CursorShape::Beam));
        let mut selection = LocalSelection::default();
        selection.start(&state, 0, 3);
        selection.extend(0, 4);
        let range = selection.range();
        let cursor = state.cursor_position();
        let cells: Vec<_> = (0..5)
            .flat_map(|row| (0..24).map(move |col| (row, col)))
            .map(|(row, col)| state.screen().cell(row, col))
            .collect();
        let mut options = effective_font_options(
            &TerminalConfig {
                system_fonts: Some(false),
                ..Default::default()
            },
            1.0,
            1.0,
        );
        let mut cache = GlyphCache::new(options.stack(1.0).unwrap());
        let mut retained = RetainedScene::new();
        retained.set_selection(range);
        with_renderer(|renderer| {
            let joined = font_pixels(renderer, &mut retained, &state, &mut cache);
            assert_eq!(
                font_pixels(renderer, &mut retained, &state, &mut cache),
                joined
            );
            let generation = cache.generation();
            for (spelling, enabled) in [
                ("ligatures", false),
                ("font_ligatures", false),
                ("font_ligatures", true),
                ("ligatures", true),
                ("ligatures", false),
                ("font_ligatures", true),
            ] {
                let config = yinz_config::config::Config::from_kdl(
                    &format!("terminal {{ system_fonts false; {spelling} {enabled}; }}"),
                    None,
                )
                .unwrap();
                let requested = effective_font_options(&config.terminal, 1.0, 1.0);
                let changed = options.ligatures != enabled;
                let update = prepare_fonts(&options, &requested).unwrap();
                assert_eq!(matches!(update, FontUpdate::ShapingOnly), changed);
                let atlases = (cache.atlases().mask.stamp(), cache.atlases().color.stamp());
                let entries = cache.entries();
                let clusters = cache.cluster_entries();
                apply_fonts(
                    &mut options,
                    &mut cache,
                    &mut retained,
                    requested.clone(),
                    update,
                );
                assert_eq!(cache.generation(), generation);
                assert_eq!(
                    (cache.atlases().mask.stamp(), cache.atlases().color.stamp()),
                    atlases
                );
                assert_eq!(cache.entries(), entries);
                assert_eq!(cache.cluster_entries(), clusters);
                if changed {
                    assert_eq!(cache.shaped_runs(), 0);
                }
                let live = font_pixels(renderer, &mut retained, &state, &mut cache);
                if changed {
                    assert!(retained.rebuilt_everything());
                }
                if enabled {
                    assert_eq!(live, joined);
                } else {
                    assert_ne!(live, joined, "toggle did not change GPU ink");
                }
                let mut fresh_cache = GlyphCache::new(requested.stack(1.0).unwrap());
                let mut fresh = RetainedScene::new();
                fresh.set_selection(range);
                assert_eq!(
                    font_pixels(renderer, &mut fresh, &state, &mut fresh_cache),
                    live,
                    "stale live ink for {spelling} {enabled}, cursor {cursor_col}"
                );
                assert_eq!(selection.range(), range);
                assert_eq!(selection.text(state.screen()).as_deref(), Some("->"));
                assert_eq!(state.cursor_position(), cursor);
                for (index, cell) in cells.iter().enumerate() {
                    assert_eq!(state.screen().cell(index / 24, index % 24), *cell);
                }
            }
        });
    }
}

#[test]
fn font_features_live_reloads_match_fresh_pixels_and_preserve_copy_cursor_and_cells() {
    use crate::emulation::screen_buffer::CursorShape;
    use crate::emulation::selection::LocalSelection;
    use crate::render::atlas::GlyphCache;
    use crate::testing::painter::Painter;
    use crate::window::{apply_fonts, effective_font_options, prepare_fonts, FontUpdate};
    use yinz_types::input::native_terminal::TerminalConfig;
    // Two cursor positions exercise interruption and reformation of the run.
    for cursor_col in [4, 10] {
        let mut state = font_state();
        Painter::apply(&mut state, |p| p.cursor(0, cursor_col, CursorShape::Beam));
        let mut selection = LocalSelection::default();
        selection.start(&state, 0, 3);
        selection.extend(0, 4);
        let range = selection.range();
        let cursor = state.cursor_position();
        let cells: Vec<_> = (0..5)
            .flat_map(|row| (0..24).map(move |col| (row, col)))
            .map(|(row, col)| state.screen().cell(row, col))
            .collect();
        let mut options = effective_font_options(
            &TerminalConfig {
                system_fonts: Some(false),
                ..Default::default()
            },
            1.0,
            1.0,
        );
        let mut cache = GlyphCache::new(options.stack(1.0).unwrap());
        let mut retained = RetainedScene::new();
        retained.set_selection(range);
        with_renderer(|renderer| {
            let joined = font_pixels(renderer, &mut retained, &state, &mut cache);
            let generation = cache.generation();
            let mut previous: Option<Vec<u8>> = None;
            // calt drives Iosevka's arrow join: each step toggles the visible run.
            for (settings, is_joined) in [
                ("font_features \"-calt\";", false),
                ("font_features \"zero\";", true),
                ("ligatures false; font_features \"zero\";", false),
                ("ligatures false; font_features \"+calt\";", true),
                ("font_features \"zero\" \"-calt\";", false),
                ("font_features;", true),
            ] {
                let config = yinz_config::config::Config::from_kdl(
                    &format!("terminal {{ system_fonts false; {settings} }}"),
                    None,
                )
                .unwrap();
                let requested = effective_font_options(&config.terminal, 1.0, 1.0);
                let update = prepare_fonts(&options, &requested).unwrap();
                assert!(matches!(update, FontUpdate::ShapingOnly), "{settings}");
                let atlases = (cache.atlases().mask.stamp(), cache.atlases().color.stamp());
                let entries = cache.entries();
                let clusters = cache.cluster_entries();
                apply_fonts(
                    &mut options,
                    &mut cache,
                    &mut retained,
                    requested.clone(),
                    update,
                );
                assert_eq!(cache.generation(), generation);
                assert_eq!(
                    (cache.atlases().mask.stamp(), cache.atlases().color.stamp()),
                    atlases
                );
                assert_eq!(cache.entries(), entries);
                assert_eq!(cache.cluster_entries(), clusters);
                assert_eq!(cache.shaped_runs(), 0);
                let live = font_pixels(renderer, &mut retained, &state, &mut cache);
                assert!(retained.rebuilt_everything());
                if is_joined {
                    assert_eq!(live, joined, "{settings}");
                } else {
                    assert_ne!(live, joined, "{settings} did not change GPU ink");
                }
                if let Some(previous) = &previous {
                    assert_ne!(&live, previous, "{settings} did not change GPU ink");
                }
                let mut fresh_cache = GlyphCache::new(requested.stack(1.0).unwrap());
                let mut fresh = RetainedScene::new();
                fresh.set_selection(range);
                assert_eq!(
                    font_pixels(renderer, &mut fresh, &state, &mut fresh_cache),
                    live,
                    "stale live ink for {settings}, cursor {cursor_col}"
                );
                assert_eq!(selection.range(), range);
                assert_eq!(selection.text(state.screen()).as_deref(), Some("->"));
                assert_eq!(state.cursor_position(), cursor);
                for (index, cell) in cells.iter().enumerate() {
                    assert_eq!(state.screen().cell(index / 24, index % 24), *cell);
                }
                previous = Some(live);
            }
        });
    }
}

#[test]
fn baseline_offset_and_cell_metrics_warmed_spacing_zoom_scale_and_reset_match_fresh_gpu_output() {
    use crate::emulation::selection::Selection;
    use crate::text::font::FaceStyle;
    use yinz_types::input::native_terminal::TerminalConfig;
    let settings = TerminalConfig {
        system_fonts: Some(false),
        ..Default::default()
    };
    let mut active = crate::window::effective_font_options(&settings, 1.0, 1.0);
    let mut cache = crate::render::atlas::GlyphCache::new(active.stack(1.0).unwrap());
    let mut retained = RetainedScene::new();
    let mut state = font_state();
    crate::testing::painter::Painter::apply(&mut state, |p| {
        p.cluster(4, 6, "👩‍💻", 2);
        p.text(4, 10, "─┌┐");
    });
    let selection = Selection::at(4, 0).extended_to(4, 7);
    let copied = selection.text(state.screen());
    retained.set_selection(Some(selection));
    with_renderer(|renderer| {
        let original_metrics = cache.metrics();
        let original = font_pixels(renderer, &mut retained, &state, &mut cache);
        assert_eq!(
            font_pixels(renderer, &mut retained, &state, &mut cache),
            original
        );
        for (width, height, zoom, scale, ligatures, offset) in [
            (1.0, 1.0, 1.0, 1.0, true, 2),
            (1.0, 1.0, 1.0, 1.0, true, -2),
            (1.0, 1.0, 1.0, 1.0, true, 64),
            (1.0, 1.0, 1.0, 1.0, true, 63),
            (1.0, 1.0, 1.0, 1.0, true, -64),
            (1.0, 1.0, 1.0, 1.0, true, 0),
            (1.5, 1.0, 1.0, 1.0, true, 2),
            (1.0, 1.25, 1.0, 1.0, true, -2),
            (0.5, 0.5, 1.0, 1.0, false, 2),
            (3.0, 3.0, 1.0, 1.0, true, -2),
            (1.375, 1.275, 1.15, 1.25, true, 2),
            (1.375, 1.275, 1.15, 1.5, true, -2),
            (1.375, 1.275, 1.15, 2.0, true, 2),
            (1.0, 1.0, 1.0, 1.0, true, 0),
            (1.001, 1.001, 1.0, 1.0, false, 0),
        ] {
            let settings = TerminalConfig {
                cell_width: Some(width),
                line_height: Some(height),
                baseline_offset: Some(offset),
                font_features: Some(vec![if offset == 63 { "-calt" } else { "+calt" }.into()]),
                font_ligatures: Some(ligatures),
                ..settings.clone()
            };
            let requested = crate::window::effective_font_options(&settings, zoom, scale);
            let face = cache.primary_of(FaceStyle::Regular);
            let update = crate::window::prepare_fonts(&active, &requested).unwrap();
            crate::window::apply_fonts(
                &mut active,
                &mut cache,
                &mut retained,
                requested.clone(),
                update,
            );
            assert_eq!(cache.primary_of(FaceStyle::Regular), face);
            let live = font_pixels(renderer, &mut retained, &state, &mut cache);
            let metrics = cache.metrics();
            let scene = retained.flatten();
            assert_eq!(
                (scene.width, scene.height),
                (24 * metrics.width, 5 * metrics.height)
            );
            // Highlight rectangles retain logical ownership in the new physical cells.
            for col in 0..8 {
                assert!(scene
                    .rects
                    .iter()
                    .any(|r| r.x == (col * metrics.width) as i32
                        && r.y == (4 * metrics.height) as i32
                        && r.width == metrics.width
                        && r.height == metrics.height));
            }
            assert_eq!(selection.text(state.screen()), copied);
            let mut fresh = crate::render::atlas::GlyphCache::new(requested.stack(1.0).unwrap());
            let mut fresh_retained = RetainedScene::new();
            fresh_retained.set_selection(Some(selection));
            assert_eq!(
                font_pixels(renderer, &mut fresh_retained, &state, &mut fresh),
                live
            );
            // +calt explicitly restores the original ligature behavior, even
            // when ligatures=false. Rounded-equivalent spacing is a no-op too.
            if metrics == original_metrics {
                assert!(
                    live == original,
                    "reset/equivalent pixels: {width} {height} {offset}"
                );
            } else {
                assert!(
                    live != original,
                    "changed pixels: {width} {height} {offset}"
                );
            }
        }
    });
}

#[test]
fn cell_metrics_complete_clusters_keep_distinct_gpu_ink_across_updates() {
    use crate::emulation::selection::Selection;
    use crate::testing::painter::Painter;
    use yinz_types::input::native_terminal::TerminalConfig;
    let settings = TerminalConfig {
        system_fonts: Some(false),
        font_size: Some(crate::text::font::test_helpers::pixels_to_points(16.0)),
        ..Default::default()
    };
    with_renderer(|renderer| {
        for (text, head, budget) in [("e\u{301}", "e", 1), ("👩‍💻", "👩", 2), ("👍🏽", "👍", 2)]
        {
            let state = Painter::state(3, 8, |p| p.cluster(1, 2, text, budget));
            let plain = Painter::state(3, 8, |p| p.cluster(1, 2, head, budget));
            let blank = Painter::state(3, 8, |_| {});
            let selection = Selection::at(1, 2).extended_to(1, 2 + budget);
            assert_eq!(selection.text(state.screen()), text);
            let mut active = crate::window::effective_font_options(&settings, 1.0, 1.0);
            let mut cache = crate::render::atlas::GlyphCache::new(active.stack(1.0).unwrap());
            let mut retained = RetainedScene::new();
            // Keep selection/cursor/background identical in all three fixtures.
            retained.set_selection(Some(selection));
            for (width, height, ligatures, zoom, scale) in [
                (1.0, 1.0, true, 1.0, 1.0),
                (0.75, 1.0, false, 1.0, 1.0),
                (0.5, 1.0, true, 1.0, 1.0),
                (0.5, 1.25, false, 1.0, 1.0),
                (1.5, 1.25, true, 1.0, 1.0),
                (0.75, 1.25, false, 1.15, 1.25),
                (1.0, 1.0, true, 1.0, 1.0),
            ] {
                let configured = TerminalConfig {
                    cell_width: Some(width),
                    line_height: Some(height),
                    font_ligatures: Some(ligatures),
                    ..settings.clone()
                };
                let requested = crate::window::effective_font_options(&configured, zoom, scale);
                let update = crate::window::prepare_fonts(&active, &requested).unwrap();
                crate::window::apply_fonts(
                    &mut active,
                    &mut cache,
                    &mut retained,
                    requested.clone(),
                    update,
                );
                let full = font_pixels(renderer, &mut retained, &state, &mut cache);
                let m = cache.metrics();
                let crop = |pixels: &[u8]| {
                    let mut ink = Vec::new();
                    for y in m.height..2 * m.height {
                        let start = (((383 - y) * 768 + 2 * m.width) * 4) as usize;
                        ink.extend_from_slice(
                            &pixels[start..start + (budget as u32 * m.width * 4) as usize],
                        );
                    }
                    ink
                };
                let mut other = RetainedScene::new();
                other.set_selection(Some(selection));
                let plain_pixels = font_pixels(renderer, &mut other, &plain, &mut cache);
                let mut empty = RetainedScene::new();
                empty.set_selection(Some(selection));
                let blank_pixels = font_pixels(renderer, &mut empty, &blank, &mut cache);
                assert_ne!(crop(&full), crop(&blank_pixels), "blank {text} at {width}");
                assert_ne!(
                    crop(&full),
                    crop(&plain_pixels),
                    "lost components: {text}, width={width}, height={height}"
                );
                let mut fresh =
                    crate::render::atlas::GlyphCache::new(requested.stack(1.0).unwrap());
                let mut fresh_scene = RetainedScene::new();
                fresh_scene.set_selection(Some(selection));
                assert_eq!(
                    full,
                    font_pixels(renderer, &mut fresh_scene, &state, &mut fresh)
                );
                assert_eq!(selection.text(state.screen()), text);
            }
        }
    });
}

#[test]
fn baseline_offset_latin_ink_moves_by_expected_physical_pixels() {
    use crate::testing::painter::Painter;
    use yinz_types::input::native_terminal::TerminalConfig;
    with_renderer(|renderer| {
        for (zoom, scale) in [(1.0, 1.0), (1.15, 1.25), (1.0, 2.0)] {
            let settings = TerminalConfig {
                system_fonts: Some(false),
                ..Default::default()
            };
            let state = Painter::state(3, 8, |p| p.text(1, 2, "A"));
            let blank = Painter::state(3, 8, |_| {});
            let mut active = crate::window::effective_font_options(&settings, zoom, scale);
            let mut cache = crate::render::atlas::GlyphCache::new(active.stack(1.0).unwrap());
            let mut retained = RetainedScene::new();
            let zero = cache.metrics();
            let original = font_pixels(renderer, &mut retained, &state, &mut cache);
            let mut empty = RetainedScene::new();
            let background = font_pixels(renderer, &mut empty, &blank, &mut cache);
            // GL readback is bottom-up; return top-down ink coordinates independent
            // of the baseline implementation. The blank has the identical cursor.
            let ink = |pixels: &[u8]| {
                let mut positions = Vec::new();
                for y in zero.height..2 * zero.height {
                    for x in 2 * zero.width..3 * zero.width {
                        let at = (((383 - y) * 768 + x) * 4) as usize;
                        if pixels[at..at + 4] != background[at..at + 4] {
                            positions.push((x, y));
                        }
                    }
                }
                positions
            };
            let original_ink = ink(&original);
            assert!(!original_ink.is_empty());
            for offset in [1, -1, 0] {
                let requested = crate::window::effective_font_options(
                    &TerminalConfig {
                        baseline_offset: Some(offset),
                        ..settings.clone()
                    },
                    zoom,
                    scale,
                );
                let delta = (offset as f32 * zoom * scale as f32).round() as i32;
                assert_eq!(
                    requested.stack(1.0).unwrap().metrics().baseline as i32,
                    zero.baseline as i32 + delta
                );
                let update = crate::window::prepare_fonts(&active, &requested).unwrap();
                crate::window::apply_fonts(
                    &mut active,
                    &mut cache,
                    &mut retained,
                    requested,
                    update,
                );
                let moved = font_pixels(renderer, &mut retained, &state, &mut cache);
                let expected: Vec<_> = original_ink
                    .iter()
                    .map(|&(x, y)| (x, (y as i32 + delta) as u32))
                    .collect();
                assert_eq!(
                    ink(&moved),
                    expected,
                    "offset={offset}, zoom={zoom}, scale={scale}"
                );
                if offset == 0 {
                    assert_eq!(moved, original);
                }
            }
        }
    });
}

#[test]
fn baseline_offset_distinct_style_families_live_gpu_output_matches_fresh() {
    use crate::emulation::selection::Selection;
    use yinz_types::input::native_terminal::TerminalConfig;
    with_renderer(|renderer| {
        for (zoom, scale) in [(1.0, 1.0), (1.15, 1.25), (1.0, 2.0)] {
            let settings = TerminalConfig {
                font_family: Some("Iosevka Term".into()),
                font_bold: Some("Noto Sans Mono CJK SC".into()),
                font_italic: Some("Noto Sans Mono CJK SC".into()),
                font_bold_italic: Some("Noto Sans Mono CJK SC".into()),
                system_fonts: Some(true),
                ..Default::default()
            };
            let mut active = crate::window::effective_font_options(&settings, zoom, scale);
            let mut cache = fixture_cache(&active);
            let state = font_state();
            let selection = Selection::at(4, 0).extended_to(4, 4);
            let copied = selection.text(state.screen());
            let mut retained = RetainedScene::new();
            retained.set_selection(Some(selection));
            let original = font_pixels(renderer, &mut retained, &state, &mut cache);
            for offset in [2, -2, 64, -64, 0] {
                let requested = crate::window::effective_font_options(
                    &TerminalConfig {
                        baseline_offset: Some(offset),
                        ..settings.clone()
                    },
                    zoom,
                    scale,
                );
                let update = crate::window::prepare_fonts(&active, &requested).unwrap();
                assert!(matches!(update, crate::window::FontUpdate::CellOnly));
                crate::window::apply_fonts(
                    &mut active,
                    &mut cache,
                    &mut retained,
                    requested.clone(),
                    update,
                );
                let live = font_pixels(renderer, &mut retained, &state, &mut cache);
                let mut fresh = fixture_cache(&requested);
                let mut fresh_scene = RetainedScene::new();
                fresh_scene.set_selection(Some(selection));
                assert_eq!(
                    live,
                    font_pixels(renderer, &mut fresh_scene, &state, &mut fresh)
                );
                assert_eq!(selection.text(state.screen()), copied);
                if offset == 0 {
                    assert_eq!(live, original);
                }
            }
        }
    });
}

#[test]
fn baseline_offset_full_apply_equivalent_reloads_keep_rows_and_gpu_uploads() {
    use crate::emulation::{color::Paints, selection::Selection};
    use crate::testing::painter::Painter;
    use crate::window::{apply_fonts, apply_settings, effective_font_options, prepare_fonts};
    use yinz_types::input::native_terminal::TerminalConfig;

    let uploads = |renderer: &Renderer| {
        [
            &renderer.solid_rows,
            &renderer.glyph_rows,
            &renderer.color_rows,
        ]
        .map(|buffer| (buffer.whole_uploads, buffer.sub_uploads))
    };
    with_renderer(|renderer| {
        for distinct_styles in [false, true] {
            for (zoom, scale) in [(1.0, 1.0), (1.15, 1.25), (1.0, 2.0)] {
                let mut settings = TerminalConfig {
                    font_family: Some("Iosevka Term".into()),
                    system_fonts: Some(distinct_styles),
                    ..Default::default()
                };
                if distinct_styles {
                    settings.font_bold = Some("Noto Sans Mono CJK SC".into());
                    settings.font_italic = settings.font_bold.clone();
                    settings.font_bold_italic = settings.font_bold.clone();
                }
                let mut paints = Paints::default();
                let mut active = effective_font_options(&settings, zoom, scale);
                let mut cache = fixture_cache(&active);
                let mut state = font_state();
                Painter::apply(&mut state, |p| p.cluster(4, 6, "👩‍💻", 2));
                let selection = Selection::at(0, 3).extended_to(0, 4);
                let copied = selection.text(state.screen());
                let mut retained = RetainedScene::new();
                retained.set_selection(Some(selection));
                let original = font_pixels(renderer, &mut retained, &state, &mut cache);
                let mut previous = original.clone();
                let dimensions = (cache.metrics().width, cache.metrics().height);
                for (offset, equivalent) in [
                    (Some(0), true),
                    (None, true),
                    (Some(64), false),
                    (Some(63), true),
                    (Some(64), true),
                    (Some(-64), false),
                    (Some(-63), true),
                    (Some(-64), true),
                    (Some(2), false),
                    (Some(-2), false),
                    (None, false),
                ] {
                    let next = TerminalConfig {
                        baseline_offset: offset,
                        ..settings.clone()
                    };
                    let requested = effective_font_options(&next, zoom, scale);
                    // Verify equivalence includes placement and distinct style
                    // fitting, independently of the regular metric comparison.
                    let mut probe = fixture_cache(&active);
                    assert_eq!(
                        probe.update_cell(&requested) == CellChange::Equivalent,
                        equivalent
                    );
                    let before = uploads(renderer);
                    let generation = cache.generation();
                    let stamps = (cache.atlases().mask.stamp(), cache.atlases().color.stamp());
                    let update = prepare_fonts(&active, &requested).unwrap();
                    apply_fonts(
                        &mut active,
                        &mut cache,
                        &mut retained,
                        requested.clone(),
                        update,
                    );
                    let next_paints = paints;
                    apply_settings(
                        &mut settings,
                        &mut paints,
                        &mut retained,
                        next.clone(),
                        next_paints,
                    );
                    assert_eq!(settings, next);
                    assert_eq!(active, requested);
                    assert_eq!((cache.metrics().width, cache.metrics().height), dimensions);

                    // Only this synchronous draw is measured. No fresh scene or
                    // atlas can force uploads between the two counter snapshots.
                    let live = font_pixels(renderer, &mut retained, &state, &mut cache);
                    let after = uploads(renderer);
                    if equivalent {
                        assert!(
                            !retained.rebuilt_everything(),
                            "{offset:?}, {zoom}, {scale}, styles={distinct_styles}"
                        );
                        assert!(retained.rebuilt_rows().is_empty());
                        assert_eq!(after, before, "equivalent reload uploaded row buffers");
                        assert_eq!(live, previous);
                        assert_eq!(cache.generation(), generation);
                        assert_eq!(
                            (cache.atlases().mask.stamp(), cache.atlases().color.stamp()),
                            stamps
                        );
                    } else {
                        assert!(retained.rebuilt_everything());
                        for (after, before) in after.into_iter().zip(before) {
                            assert!(
                                after.0 > before.0,
                                "effective baseline change must upload each row buffer"
                            );
                        }
                        let mut fresh_cache = fixture_cache(&requested);
                        let mut fresh = RetainedScene::new();
                        fresh.set_selection(Some(selection));
                        assert_eq!(
                            live,
                            font_pixels(renderer, &mut fresh, &state, &mut fresh_cache)
                        );
                        // Restore the live scene/atlases before measuring the
                        // next reload; the comparator intentionally used new ones.
                        assert_eq!(
                            live,
                            font_pixels(renderer, &mut retained, &state, &mut cache)
                        );
                    }
                    if offset.is_none() {
                        assert_eq!(live, original);
                    }
                    assert_eq!(selection.text(state.screen()), copied);
                    previous = live;
                }
            }
        }
    });
}

fn baseline_offset_image_state() -> crate::emulation::terminal::TerminalState {
    baseline_offset_image_state_with([0, 255, 0, 255])
}

fn baseline_offset_image_state_with(color: [u8; 4]) -> crate::emulation::terminal::TerminalState {
    use crate::testing::painter::{residency, sixel_chunk, Painter, Place};
    let mut state = font_state();
    Painter::apply(&mut state, |p| {
        p.cluster(4, 6, "👩‍💻", 2);
        p.graphics(&[
            residency(1, 12, 8, color),
            Place::of(1, 12, 8).at(1, 20).record(),
            sixel_chunk(3, 20, 8, 6, "\x1bP0;1;0q\"1;1;8;6#0;2;100;0;0!8~\x1b\\"),
        ]);
    });
    state
}

#[derive(Debug, PartialEq)]
struct InlineImageResources {
    vertices: Vec<f32>,
    batches: Vec<(ImageKey, ImageDepth, i32, i32)>,
    textures: HashMap<ImageKey, (glow::Texture, u64)>,
}

fn baseline_offset_image_resources(renderer: &Renderer) -> InlineImageResources {
    InlineImageResources {
        vertices: renderer.image_vertices.clone(),
        batches: renderer
            .image_batches
            .iter()
            .map(|b| (b.key, b.depth, b.first, b.count))
            .collect(),
        textures: renderer
            .images
            .iter()
            .map(|(&k, v)| (k, (v.texture, v.revision)))
            .collect(),
    }
}

#[test]
fn baseline_offset_full_apply_retains_inline_image_vertices_and_pixels() {
    use crate::emulation::{color::Paints, selection::Selection};
    use crate::window::{apply_fonts, apply_settings, effective_font_options, prepare_fonts};
    use yinz_types::input::native_terminal::TerminalConfig;
    with_renderer(|renderer| {
        for (zoom, scale) in [(1.0, 1.0), (1.15, 1.25), (1.0, 2.0)] {
            let mut settings = TerminalConfig {
                system_fonts: Some(false),
                ..Default::default()
            };
            let mut paints = Paints::default();
            let mut active = effective_font_options(&settings, zoom, scale);
            let mut cache = fixture_cache(&active);
            let state = baseline_offset_image_state();
            let selection = Selection::at(0, 3).extended_to(0, 4);
            let copied = selection.text(state.screen());
            let mut retained = RetainedScene::new();
            retained.set_selection(Some(selection));
            let original = font_pixels(renderer, &mut retained, &state, &mut cache);
            let metrics = cache.metrics();
            assert_eq!(retained.images().len(), 2);
            assert_eq!(renderer.images.len(), 2);
            assert!(!renderer.image_vertices.is_empty());
            let quads = retained.images().to_vec();
            let resident = retained.resident_images().to_vec();
            let resources = baseline_offset_image_resources(renderer);
            // These opaque, nonempty image regions contain no text or cursor.
            let image_pixels = |pixels: &[u8]| {
                quads
                    .iter()
                    .flat_map(|q| {
                        (q.y..q.y + q.height as i32).flat_map(move |y| {
                            (q.x..q.x + q.width as i32).map(move |x| {
                                let at = (((383 - y) * 768 + x) * 4) as usize;
                                <[u8; 4]>::try_from(&pixels[at..at + 4]).unwrap()
                            })
                        })
                    })
                    .collect::<Vec<_>>()
            };
            let original_images = image_pixels(&original);
            assert!(original_images.contains(&[0, 255, 0, 255]));
            assert!(original_images.contains(&[255, 0, 0, 255]));
            for offset in [2, -2, 0] {
                let next = TerminalConfig {
                    baseline_offset: Some(offset),
                    ..settings.clone()
                };
                let requested = effective_font_options(&next, zoom, scale);
                let update = prepare_fonts(&active, &requested).unwrap();
                let before = (renderer.image_syncs, renderer.image_uploads);
                let rows = [
                    &renderer.solid_rows,
                    &renderer.glyph_rows,
                    &renderer.color_rows,
                ]
                .map(|r| r.whole_uploads);
                apply_fonts(
                    &mut active,
                    &mut cache,
                    &mut retained,
                    requested.clone(),
                    update,
                );
                let next_paints = paints;
                apply_settings(
                    &mut settings,
                    &mut paints,
                    &mut retained,
                    next.clone(),
                    next_paints,
                );
                let live = font_pixels(renderer, &mut retained, &state, &mut cache);
                // One synchronous live draw only; comparators/switches are outside
                // this interval, so they cannot manufacture an image upload.
                assert_eq!(
                    (renderer.image_syncs, renderer.image_uploads),
                    before,
                    "offset={offset}, zoom={zoom}, scale={scale}"
                );
                assert!(!retained.replaced_images());
                assert!(retained.rebuilt_everything());
                for (r, before) in [
                    &renderer.solid_rows,
                    &renderer.glyph_rows,
                    &renderer.color_rows,
                ]
                .into_iter()
                .zip(rows)
                {
                    assert!(r.whole_uploads > before);
                }
                assert_eq!(baseline_offset_image_resources(renderer), resources);
                assert_eq!(retained.images(), quads);
                assert_eq!(retained.resident_images(), resident);
                assert_eq!(image_pixels(&live), original_images);
                assert_eq!(
                    (cache.metrics().width, cache.metrics().height),
                    (metrics.width, metrics.height)
                );
                assert_eq!(
                    cache.metrics().baseline as i32,
                    metrics.baseline as i32 + (offset as f32 * zoom * scale as f32).round() as i32
                );
                assert_eq!(selection.text(state.screen()), copied);
                assert_eq!(settings, next);
                if offset == 0 {
                    assert_eq!(live, original);
                } else {
                    assert_ne!(live, original);
                }
                let mut fresh = RetainedScene::new();
                fresh.set_selection(Some(selection));
                let mut fresh_cache = fixture_cache(&requested);
                assert_eq!(
                    font_pixels(renderer, &mut fresh, &state, &mut fresh_cache),
                    live
                );
                assert_eq!(
                    font_pixels(renderer, &mut retained, &state, &mut cache),
                    live
                );
                assert_eq!(baseline_offset_image_resources(renderer), resources);
            }
        }
    });
}

#[test]
fn baseline_offset_inline_image_changes_still_sync_and_match_fresh_pixels() {
    use crate::render::scene::{CellRect, HeldOut};
    use crate::testing::painter::{residency, Painter, Place};
    use crate::window::{apply_fonts, effective_font_options, prepare_fonts};
    use yinz_types::{
        input::native_terminal::TerminalConfig,
        structured_render::{GeometryRecord, PaneRect, PANE_SELECTABLE},
    };
    with_renderer(|renderer| {
        let mut settings = TerminalConfig {
            system_fonts: Some(false),
            ..Default::default()
        };
        let mut active = effective_font_options(&settings, 1.0, 1.0);
        let mut cache = fixture_cache(&active);
        let mut state = baseline_offset_image_state();
        let mut retained = RetainedScene::new();
        let mut held = vec![];
        font_pixels(renderer, &mut retained, &state, &mut cache);
        for change in [
            "move", "revision", "width", "height", "pane", "held", "unheld", "delete",
        ] {
            let old_quads = retained.images().to_vec();
            match change {
                "move" => Painter::apply_marking(&mut state, &mut retained, |p| {
                    p.graphics(&[Place::of(1, 12, 8).at(1, 19).offset(3, 0).record()])
                }),
                "revision" => Painter::apply_marking(&mut state, &mut retained, |p| {
                    p.graphics(&[residency(1, 12, 8, [0, 0, 255, 255])])
                }),
                "width" => settings.cell_width = Some(1.5),
                "height" => settings.line_height = Some(1.5),
                "pane" => Painter::apply_marking(&mut state, &mut retained, |p| {
                    p.geometry(&GeometryRecord {
                        panes: vec![
                            PaneRect {
                                x: 0,
                                y: 0,
                                cols: 19,
                                rows: 5,
                                top: 0,
                                bottom: 0,
                                left: 0,
                                right: 0,
                                flags: PANE_SELECTABLE,
                            },
                            PaneRect {
                                x: 19,
                                y: 0,
                                cols: 1,
                                rows: 5,
                                top: 0,
                                bottom: 0,
                                left: 0,
                                right: 0,
                                flags: PANE_SELECTABLE,
                            },
                        ],
                    })
                }),
                "held" => {
                    held = vec![HeldOut {
                        content: CellRect {
                            x: 19,
                            y: 1,
                            cols: 2,
                            rows: 1,
                        },
                        covers: vec![],
                    }]
                },
                "unheld" => held.clear(),
                "delete" => Painter::apply_marking(&mut state, &mut retained, |p| p.full_repaint()),
                _ => unreachable!(),
            }
            retained.set_held_out(held.clone());
            let requested = effective_font_options(&settings, 1.0, 1.0);
            let update = prepare_fonts(&active, &requested).unwrap();
            apply_fonts(
                &mut active,
                &mut cache,
                &mut retained,
                requested.clone(),
                update,
            );
            let before = (renderer.image_syncs, renderer.image_uploads);
            let live = font_pixels(renderer, &mut retained, &state, &mut cache);
            assert!(retained.replaced_images(), "{change}");
            assert_eq!(renderer.image_syncs, before.0 + 1, "{change}");
            assert_eq!(
                renderer.image_uploads,
                before.1 + usize::from(!retained.images().is_empty()),
                "{change}"
            );
            assert_ne!(retained.images(), old_quads, "{change}");
            if change == "revision" {
                assert_eq!(
                    renderer.images[&ImageKey::Kitty(1)].revision,
                    retained
                        .all_images()
                        .iter()
                        .find(|q| q.key == ImageKey::Kitty(1))
                        .unwrap()
                        .revision
                );
            }
            if change == "delete" {
                assert!(renderer.image_vertices.is_empty());
                assert!(renderer.image_batches.is_empty());
                assert!(renderer.images.is_empty());
                assert!(retained.resident_images().is_empty());
            }
            let mut fresh = RetainedScene::new();
            fresh.set_held_out(held.clone());
            let mut fresh_cache = fixture_cache(&requested);
            assert_eq!(
                font_pixels(renderer, &mut fresh, &state, &mut fresh_cache),
                live,
                "{change}"
            );
            assert_eq!(retained.all_images(), fresh.all_images(), "{change}");
            assert_eq!(retained.images(), fresh.images(), "{change}");
            assert_eq!(
                retained.resident_images(),
                fresh.resident_images(),
                "{change}"
            );
            assert_eq!(
                font_pixels(renderer, &mut retained, &state, &mut cache),
                live
            );
        }
    });
}

#[test]
fn baseline_offset_inline_images_initialize_on_scene_switch_and_clear() {
    use crate::emulation::color::Paints;
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
    use crate::testing::painter::{Painter, Place};
    use yinz_types::input::native_terminal::TerminalConfig;
    with_renderer(|renderer| {
        let options = crate::window::effective_font_options(
            &TerminalConfig {
                system_fonts: Some(false),
                ..Default::default()
            },
            1.0,
            1.0,
        );
        let mut cache = fixture_cache(&options);
        let state_a = baseline_offset_image_state();
        let mut state_b = baseline_offset_image_state();
        Painter::apply(&mut state_b, |p| {
            p.graphics(&[Place::of(1, 12, 8).at(1, 19).record()]);
        });
        let mut a = RetainedScene::new();
        let mut b = RetainedScene::new();
        // Pre-refresh both scenes to remove their initial change flags before
        // the renderer ever sees them. Identity must initialize image resources.
        for (scene, state) in [(&mut a, &state_a), (&mut b, &state_b)] {
            for _ in 0..2 {
                scene.refresh(
                    SceneInputs {
                        state,
                        phase: BlinkPhase::On,
                        paints: &Paints::default(),
                        cursor: CursorOptions::default(),
                        hovered_link: None,
                        preedit: None,
                    },
                    &mut cache,
                );
            }
            assert!(!scene.replaced_images());
            assert!(!scene.rebuilt_everything());
        }
        let before = (renderer.image_syncs, renderer.image_uploads);
        let pixels_a = font_pixels(renderer, &mut a, &state_a, &mut cache);
        assert_eq!(
            (renderer.image_syncs, renderer.image_uploads),
            (before.0 + 1, before.1 + 1)
        );
        assert_eq!(renderer.images.len(), 2);
        let before = (renderer.image_syncs, renderer.image_uploads);
        let pixels_b = font_pixels(renderer, &mut b, &state_b, &mut cache);
        assert_eq!(
            (renderer.image_syncs, renderer.image_uploads),
            (before.0 + 1, before.1 + 1)
        );
        assert!(pixels_a != pixels_b, "the moved image must change pixels");
        let before = (renderer.image_syncs, renderer.image_uploads);
        assert_eq!(
            font_pixels(renderer, &mut a, &state_a, &mut cache),
            pixels_a
        );
        assert_eq!(
            (renderer.image_syncs, renderer.image_uploads),
            (before.0 + 1, before.1 + 1)
        );
        // Clearing must also reinitialize an unchanged, already refreshed scene.
        renderer.clear_images();
        assert!(renderer.images.is_empty());
        let before = (renderer.image_syncs, renderer.image_uploads);
        assert_eq!(
            font_pixels(renderer, &mut a, &state_a, &mut cache),
            pixels_a
        );
        assert_eq!(
            (renderer.image_syncs, renderer.image_uploads),
            (before.0 + 1, before.1 + 1)
        );
        assert_eq!(renderer.images.len(), 2);
        let before = (renderer.image_syncs, renderer.image_uploads);
        assert_eq!(
            font_pixels(renderer, &mut a, &state_a, &mut cache),
            pixels_a
        );
        assert_eq!((renderer.image_syncs, renderer.image_uploads), before);
        // A new connection can reuse both ID and revision with different pixels.
        let reconnected = baseline_offset_image_state_with([0, 0, 255, 255]);
        renderer.clear_images();
        let mut fresh = RetainedScene::new();
        let mut expected = pixels_a.clone();
        let mut changed = 0;
        for pixel in expected.as_chunks_mut::<4>().0 {
            if *pixel == [0, 255, 0, 255] {
                pixel.copy_from_slice(&[0, 0, 255, 255]);
                changed += 1;
            }
        }
        assert_eq!(changed, 12 * 8);
        assert!(
            font_pixels(renderer, &mut fresh, &reconnected, &mut cache) == expected,
            "clear must upload new pixels for the reused ID/revision"
        );
        assert_eq!(a.all_images()[1].key, fresh.all_images()[1].key);
        assert_eq!(a.all_images()[1].revision, fresh.all_images()[1].revision);
    });
}

fn baseline_offset_atlas_retry_pressure(
    cache: &mut crate::render::atlas::GlyphCache,
    ordinary: bool,
) {
    use crate::text::font::FaceStyle;
    for budget in 1..=32768 {
        cache.glyph(FaceStyle::Regular, 'A', budget);
        if cache.exhausted() {
            break;
        }
    }
    assert!(cache.exhausted());
    assert!(cache.may_flush(std::time::Instant::now()));
    if ordinary {
        assert_eq!(cache.entries(), 32768);
    } else {
        assert!(cache.entries() < 32768);
    }
}

fn baseline_offset_atlas_retry_pixel(pixels: &[u8], x: u32, y: u32) -> [u8; 4] {
    let at = (((383 - y) * 768 + x) * 4) as usize;
    pixels[at..at + 4].try_into().unwrap()
}

fn baseline_offset_atlas_retry_images(renderer: &mut Renderer, change: &str, ordinary: bool) {
    use crate::emulation::selection::Selection;
    use crate::render::{
        atlas::GlyphCache,
        scene::{CellRect, HeldOut},
    };
    use crate::testing::painter::{residency, sixel_chunk, Painter, Place};
    use crate::text::font::FontOptions;
    use yinz_types::structured_render::{GeometryRecord, PaneRect, PANE_SELECTABLE};
    let mut options = FontOptions {
        system_fonts: false,
        ..Default::default()
    };
    let make_cache = |options: &FontOptions| {
        let fonts = options.stack(1.0).unwrap();
        if ordinary {
            GlyphCache::new(fonts)
        } else {
            GlyphCache::tiny(fonts)
        }
    };
    let mut cache = make_cache(&options);
    let mut state = Painter::state(4, 8, |p| {
        p.text(0, 0, "A");
        p.text(0, 5, "A");
        p.graphics(&[
            residency(1, 24, 8, [255; 4]),
            Place::of(1, 24, 8).at(1, 1).record(),
            sixel_chunk(3, 4, 8, 6, "\x1bP0;1;0q\"1;1;8;6#0;2;100;0;0!8~\x1b\\"),
        ]);
    });
    let held = || {
        vec![HeldOut {
            content: CellRect {
                x: 1,
                y: 1,
                cols: 3,
                rows: 1,
            },
            covers: vec![],
        }]
    };
    let mut retained = RetainedScene::new();
    // Keep selection out of the old image probe when taller cells move that
    // physical point into text row zero.
    let selection = Selection::at(0, 5).extended_to(0, 6);
    let copied = selection.text(state.screen());
    retained.set_selection(Some(selection));
    let mut held_regions = if change == "unheld" { held() } else { vec![] };
    retained.set_held_out(held_regions.clone());
    // Every scenario has its own cache, scene and connection-owned image state.
    renderer.clear_images();
    let original = font_pixels(renderer, &mut retained, &state, &mut cache);
    assert!(!cache.exhausted(), "initial compact scene must fit");
    assert_eq!(retained.all_images().len(), 2);
    assert_eq!(renderer.images.len(), 2);
    let metrics = cache.metrics();
    let old_point = (metrics.width, metrics.height);
    let sixel_point = (4 * metrics.width, 3 * metrics.height);
    let black = [0, 0, 0, 255];
    assert_eq!(
        baseline_offset_atlas_retry_pixel(&original, old_point.0, old_point.1),
        if change == "unheld" { black } else { [255; 4] }
    );
    assert_eq!(
        baseline_offset_atlas_retry_pixel(&original, sixel_point.0, sixel_point.1),
        [255, 0, 0, 255]
    );
    let identity = retained.identity();
    let original_resources = baseline_offset_image_resources(renderer);
    match change {
        "move" => Painter::apply_marking(&mut state, &mut retained, |p| {
            p.graphics(&[Place::of(1, 24, 8).at(1, 4).record()]);
        }),
        "revision" => Painter::apply_marking(&mut state, &mut retained, |p| {
            p.graphics(&[residency(1, 24, 8, [0, 0, 255, 255])]);
        }),
        "delete" => Painter::apply_marking(&mut state, &mut retained, |p| {
            p.full_repaint();
            p.text(0, 0, "A");
            p.text(0, 5, "A");
        }),
        "sixel" => Painter::apply_marking(&mut state, &mut retained, |p| {
            p.graphics(&[sixel_chunk(
                3,
                4,
                8,
                6,
                "\x1bP0;1;0q\"1;1;8;6#0;2;0;0;100!8~\x1b\\",
            )]);
        }),
        "pane" => Painter::apply_marking(&mut state, &mut retained, |p| {
            p.geometry(&GeometryRecord {
                panes: vec![PaneRect {
                    x: 0,
                    y: 0,
                    cols: 2,
                    rows: 4,
                    top: 0,
                    bottom: 0,
                    left: 0,
                    right: 0,
                    flags: PANE_SELECTABLE,
                }],
            });
        }),
        "held" => held_regions = held(),
        "unheld" => held_regions.clear(),
        "width" => {
            options.cell.cell_width = 1.5;
            assert_eq!(cache.update_cell(&options), CellChange::GlyphPlacement);
        },
        "height" => {
            options.cell.line_height = 1.5;
            assert_eq!(cache.update_cell(&options), CellChange::GlyphPlacement);
        },
        "baseline" => {
            options.cell.baseline_offset = 2.0;
            assert_eq!(cache.update_cell(&options), CellChange::GlyphPlacement);
        },
        "unchanged" => {},
        _ => unreachable!(),
    }
    retained.set_held_out(held_regions.clone());
    // update_cell already flushes. Fill afterward to prove an additional,
    // eligible renewal occurs inside this measured public refresh/draw.
    let generation = cache.generation();
    let flushes = cache.flushes();
    baseline_offset_atlas_retry_pressure(&mut cache, ordinary);
    let before = (renderer.image_syncs, renderer.image_uploads);
    let rows_before = renderer.glyph_rows.whole_uploads;
    // Exactly one synchronous draw, with no comparator/identity switch in this
    // interval: these call deltas cannot depend on scheduling or render counts.
    let live = font_pixels(renderer, &mut retained, &state, &mut cache);
    assert_eq!(cache.flushes(), flushes + 1, "{change}");
    assert_ne!(cache.generation(), generation);
    assert_eq!(retained.identity(), identity);
    assert!(!cache.exhausted(), "post-renewal scene must fit: {change}");
    assert!(retained.rebuilt_everything());
    assert!(renderer.glyph_rows.whole_uploads > rows_before);
    let pixel = |x, y| baseline_offset_atlas_retry_pixel(&live, x, y);
    // Independent color/location oracles precede fresh-scene comparisons and
    // notification assertions, exposing actual stale pixels on the old code.
    match change {
        "move" => {
            assert_eq!(
                pixel(old_point.0, old_point.1),
                black,
                "obsolete image position"
            );
            assert_eq!(pixel(4 * metrics.width, metrics.height), [255; 4]);
        },
        "revision" => assert_eq!(pixel(old_point.0, old_point.1), [0, 0, 255, 255]),
        "delete" => {
            assert_eq!(pixel(old_point.0, old_point.1), black);
            assert_eq!(pixel(sixel_point.0, sixel_point.1), black);
        },
        "sixel" => assert_eq!(pixel(sixel_point.0, sixel_point.1), [0, 0, 255, 255]),
        "held" => assert_eq!(pixel(old_point.0, old_point.1), black),
        "unheld" => assert_eq!(pixel(old_point.0, old_point.1), [255; 4]),
        "pane" => {
            assert_eq!(pixel(old_point.0, old_point.1), [255; 4]);
            assert_eq!(pixel(2 * metrics.width, metrics.height), black);
        },
        "width" | "height" => {
            assert_eq!(pixel(old_point.0, old_point.1), black);
            assert_eq!(
                pixel(cache.metrics().width, cache.metrics().height),
                [255; 4]
            );
        },
        "unchanged" | "baseline" => {
            assert_eq!(pixel(old_point.0, old_point.1), [255; 4]);
            assert_eq!(pixel(sixel_point.0, sixel_point.1), [255, 0, 0, 255]);
            assert_eq!(
                baseline_offset_image_resources(renderer),
                original_resources
            );
        },
        _ => unreachable!(),
    }
    let changed = !matches!(change, "baseline" | "unchanged");
    assert_eq!(retained.replaced_images(), changed, "{change}");
    assert_eq!(
        renderer.image_syncs,
        before.0 + usize::from(changed),
        "{change}"
    );
    assert_eq!(
        renderer.image_uploads,
        before.1 + usize::from(changed && !retained.images().is_empty()),
        "{change}"
    );
    let mut expected_vertices = vec![];
    for image in retained.images() {
        push_image_vertices(&mut expected_vertices, image);
    }
    assert_eq!(renderer.image_vertices, expected_vertices);
    assert_eq!(
        renderer
            .image_batches
            .iter()
            .map(|b| b.count as usize)
            .sum::<usize>(),
        retained.images().len() * 6
    );
    assert_eq!(renderer.images.len(), retained.resident_images().len());
    for image in retained.all_images() {
        assert_eq!(renderer.images[&image.key].revision, image.revision);
    }
    if change == "delete" {
        assert!(renderer.image_batches.is_empty());
        assert!(renderer.images.is_empty());
    }
    assert_eq!(selection.text(state.screen()), copied);
    let mut fresh = RetainedScene::new();
    fresh.set_selection(Some(selection));
    fresh.set_held_out(held_regions);
    let mut fresh_cache = make_cache(&options);
    assert!(
        font_pixels(renderer, &mut fresh, &state, &mut fresh_cache) == live,
        "live/fresh frame mismatch: {change}"
    );
    assert!(!fresh_cache.exhausted());
    assert_eq!(retained.all_images(), fresh.all_images());
    assert_eq!(retained.images(), fresh.images());
    assert_eq!(retained.resident_images(), fresh.resident_images());
    // Restore live resources after the independent comparator before taking
    // counters for another unchanged public refresh/draw.
    assert!(font_pixels(renderer, &mut retained, &state, &mut cache) == live);
    let resources = baseline_offset_image_resources(renderer);
    let before = (renderer.image_syncs, renderer.image_uploads);
    assert!(font_pixels(renderer, &mut retained, &state, &mut cache) == live);
    assert!(!retained.replaced_images());
    assert!(!retained.rebuilt_everything());
    assert!(retained.rebuilt_rows().is_empty());
    assert_eq!((renderer.image_syncs, renderer.image_uploads), before);
    assert_eq!(baseline_offset_image_resources(renderer), resources);
    assert_eq!(cache.flushes(), flushes + 1);
}

#[test]
fn baseline_offset_atlas_retry_moved_image_matches_independent_pixels() {
    with_renderer(|renderer| baseline_offset_atlas_retry_images(renderer, "move", false));
}

#[test]
fn baseline_offset_atlas_retry_ordinary_entry_limit_moves_image_pixels() {
    with_renderer(|renderer| baseline_offset_atlas_retry_images(renderer, "move", true));
}

#[test]
fn baseline_offset_atlas_retry_image_updates_and_clipping_match_fresh_pixels() {
    with_renderer(|renderer| {
        for change in [
            "revision", "delete", "sixel", "held", "unheld", "pane", "width", "height",
        ] {
            baseline_offset_atlas_retry_images(renderer, change, false);
        }
    });
}

#[test]
fn baseline_offset_atlas_retry_text_only_renewal_retains_image_resources() {
    with_renderer(|renderer| {
        for change in ["unchanged", "baseline"] {
            baseline_offset_atlas_retry_images(renderer, change, false);
        }
    });
}

#[test]
fn underline_metrics_saved_reload_updates_only_solids_and_survives_skipped_draws() {
    use crate::emulation::{color::Paints, selection::Selection, terminal::TerminalState};
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
    use crate::testing::painter::Painter;
    use crate::window::{effective_font_options, refresh_drawable, PreparedReload};
    use yinz_cli::args::CliArgs;
    use yinz_types::structured_render::{WireColor, UNDERLINE_SHIFT, UNDERLINE_STRAIGHT};

    with_renderer(|renderer| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.kdl");
        let write = |settings: &str| {
            std::fs::write(
                &path,
                format!("terminal {{ system_fonts false; {settings} }}"),
            )
            .unwrap();
        };
        write("");
        let opts = CliArgs {
            config: Some(path.clone()),
            config_dir: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let mut settings =
            yinz_cli::setup::Setup::config_without_layout(&opts, &crate::testing::paths())
                .unwrap()
                .0
                .terminal;
        let mut paints = Paints::default();
        let (zoom, scale) = (1.15, 1.25);
        let mut active = effective_font_options(&settings, zoom, scale);
        let mut cache = fixture_cache(&active);
        let mut state = baseline_offset_image_state();
        let red = [245, 37, 81, 255];
        Painter::apply(&mut state, |p| {
            p.styled(0, 8, " ", |cell| {
                cell.attrs |= UNDERLINE_STRAIGHT << UNDERLINE_SHIFT;
                cell.underline_color = WireColor::Rgb(red[0], red[1], red[2]).pack();
            });
        });
        let selection = Selection::at(0, 3).extended_to(0, 4);
        let copied = selection.text(state.screen());
        let mut retained = RetainedScene::new();
        retained.set_selection(Some(selection));
        let target = (768, 384);
        let refresh = |size,
                       scene: &mut RetainedScene,
                       state: &TerminalState,
                       paints: &Paints,
                       cache: &mut crate::render::atlas::GlyphCache| {
            refresh_drawable(
                size,
                scene,
                SceneInputs {
                    state,
                    phase: BlinkPhase::On,
                    paints,
                    cursor: CursorOptions::default(),
                    hovered_link: None,
                    preedit: None,
                },
                cache,
            )
        };
        let uploads = |renderer: &Renderer| {
            [
                &renderer.solid_rows,
                &renderer.glyph_rows,
                &renderer.color_rows,
            ]
            .map(|rows| (rows.whole_uploads, rows.sub_uploads))
        };
        let atlas_stamps = |cache: &crate::render::atlas::GlyphCache| {
            (cache.atlases().mask.stamp(), cache.atlases().color.stamp())
        };
        let image_resources = baseline_offset_image_resources;

        assert_eq!(
            refresh(Some(target), &mut retained, &state, &paints, &mut cache),
            Some(target)
        );
        let original = draw_and_read(renderer, &retained, cache.atlases(), target);
        let metrics = cache.metrics();
        let x = 8 * metrics.width + metrics.width / 2;
        assert_eq!(
            baseline_offset_atlas_retry_pixel(&original, x, metrics.underline_top),
            red
        );
        let original_uploads = uploads(renderer);
        let generation = cache.generation();
        let font = cache.primary_of(crate::text::font::FaceStyle::Regular);
        let entries = cache.entries();
        let runs = cache.shaped_runs();
        let stamps = atlas_stamps(&cache);
        let images = image_resources(renderer);
        assert!(!images.vertices.is_empty());
        let row = retained.rows()[0].glyphs.clone();
        for (fragment, offset) in [
            ("underline_offset 0; underline_thickness 0;", 0),
            ("underline_offset -4; underline_thickness 1;", -4),
        ] {
            write(fragment);
            PreparedReload::load(&crate::testing::paths(), &opts, &active, zoom, scale)
                .unwrap()
                .apply(
                    &mut active,
                    &mut cache,
                    &mut retained,
                    &mut settings,
                    &mut paints,
                );
            refresh(Some(target), &mut retained, &state, &paints, &mut cache).unwrap();
            let live = draw_and_read(renderer, &retained, cache.atlases(), target);
            let uploaded = uploads(renderer);
            assert!(!retained.rebuilt_everything());
            assert!(retained.rebuilt_rows().is_empty());
            assert_eq!(cache.generation(), generation);
            assert_eq!(
                cache.primary_of(crate::text::font::FaceStyle::Regular),
                font
            );
            assert_eq!((cache.entries(), cache.shaped_runs()), (entries, runs));
            assert_eq!(atlas_stamps(&cache), stamps);
            assert_eq!(image_resources(renderer), images);
            assert_eq!(uploaded[1..], original_uploads[1..]);
            assert_eq!(retained.rows()[0].glyphs, row);
            if offset == 0 {
                assert_eq!(uploaded[0], original_uploads[0]);
                assert!(retained.rebuilt_solid_rows().is_empty());
                assert_eq!(live, original);
            } else {
                assert_ne!(uploaded[0], original_uploads[0]);
                assert_eq!(retained.rebuilt_solid_rows(), &[0]);
                let top = metrics.underline_top - 6;
                assert_eq!(cache.metrics().underline_top, top);
                assert_eq!(baseline_offset_atlas_retry_pixel(&live, x, top), red);
                assert_ne!(baseline_offset_atlas_retry_pixel(&original, x, top), red);
            }
        }

        let prior = draw_and_read(renderer, &retained, cache.atlases(), target);
        let prior_uploads = uploads(renderer);
        let prior_row = retained.rows()[0].rects.clone();
        let dirty_color = [17, 232, 177, 255];
        let damage = Painter::applied(&mut state, |p| {
            p.styled(2, 7, " ", |cell| {
                cell.bg = WireColor::Rgb(dirty_color[0], dirty_color[1], dirty_color[2]).pack()
            });
        })
        .damage;
        retained.mark(&damage);
        write("underline_offset -7; underline_thickness 2;");
        PreparedReload::load(&crate::testing::paths(), &opts, &active, zoom, scale)
            .unwrap()
            .apply(
                &mut active,
                &mut cache,
                &mut retained,
                &mut settings,
                &mut paints,
            );
        for skipped in [None, Some((0, target.1)), Some((target.0, 0))] {
            assert_eq!(
                refresh(skipped, &mut retained, &state, &paints, &mut cache),
                None
            );
            assert_eq!(retained.rows()[0].rects, prior_row);
            assert_eq!(uploads(renderer), prior_uploads);
        }
        assert_eq!(
            refresh(Some(target), &mut retained, &state, &paints, &mut cache),
            Some(target)
        );
        assert!(!retained.rebuilt_everything());
        assert_eq!(retained.rebuilt_solid_rows(), &[0, 2]);
        assert_eq!(retained.rebuilt_rows(), &[2]);
        let live = draw_and_read(renderer, &retained, cache.atlases(), target);
        let spot = (7 * metrics.width + 1, 2 * metrics.height + 1);
        let top = metrics.underline_top - 10;
        assert_eq!(cache.metrics().underline_top, top);
        for (point, color) in [((x, top), red), (spot, dirty_color)] {
            assert_ne!(
                baseline_offset_atlas_retry_pixel(&prior, point.0, point.1),
                color
            );
            assert_eq!(
                baseline_offset_atlas_retry_pixel(&live, point.0, point.1),
                color
            );
        }
        assert_eq!(atlas_stamps(&cache), stamps);
        assert_eq!(image_resources(renderer), images);
        assert_eq!(selection.text(state.screen()), copied);

        let mut fresh = RetainedScene::new();
        fresh.set_selection(Some(selection));
        let mut fresh_cache = fixture_cache(&active);
        refresh(Some(target), &mut fresh, &state, &paints, &mut fresh_cache).unwrap();
        assert_eq!(
            live,
            draw_and_read(renderer, &fresh, fresh_cache.atlases(), target)
        );
    });
}

#[test]
fn underline_metrics_repeated_updates_preserve_order_over_missing_glyph_boxes() {
    use crate::testing::painter::Painter;
    use crate::window::{apply_fonts, effective_font_options, prepare_fonts};
    use yinz_config::config::Config;
    use yinz_types::structured_render::{
        WireColor, UNDERLINE_DOTTED, UNDERLINE_SHIFT, UNDERLINE_STRAIGHT,
    };
    with_renderer(|renderer| {
        let settings = |suffix: &str| {
            Config::from_kdl(
                &format!("terminal {{ system_fonts false; {suffix} }}"),
                None,
            )
            .unwrap()
            .terminal
        };
        let mut active = effective_font_options(&settings(""), 1.0, 1.0);
        let mut cache = fixture_cache(&active);
        let mut retained = RetainedScene::new();
        let line_color = [158, 28, 233, 255];
        let box_color = [242, 151, 77, 255];
        let dotted_color = [6, 248, 113];
        let missing_style = |cell: &mut yinz_types::structured_render::WireCell| {
            cell.attrs |= UNDERLINE_STRAIGHT << UNDERLINE_SHIFT;
            cell.fg = WireColor::Rgb(box_color[0], box_color[1], box_color[2]).pack();
            cell.underline_color =
                WireColor::Rgb(line_color[0], line_color[1], line_color[2]).pack();
        };
        let state = Painter::state(4, 12, |p| {
            p.styled(0, 0, "\u{10fffd}", missing_style);
            p.styled(0, 1, " ", |cell| {
                cell.attrs |= UNDERLINE_DOTTED << UNDERLINE_SHIFT;
                cell.underline_color =
                    WireColor::Rgb(dotted_color[0], dotted_color[1], dotted_color[2]).pack();
            });
            p.group_styled(0, 4, &[("a", 1), ("\u{10fffd}", 1)], missing_style);
        });
        let mut previous = font_pixels(renderer, &mut retained, &state, &mut cache);
        let metrics = cache.metrics();
        let middle = metrics.height / 2;
        let box_top = metrics.height / 8 + metrics.stroke;
        let dotted_count = |retained: &RetainedScene| {
            retained.rows()[0]
                .rects
                .iter()
                .filter(|rect| rect.color == dotted_color)
                .count()
        };
        let mut counts = vec![dotted_count(&retained)];
        let mut expected_frames = Vec::new();
        for (y, thickness) in [(middle, 2), (middle - 2, -3), (middle + 2, 3)] {
            let offset = y as i32 - metrics.underline_top as i32;
            let requested = effective_font_options(
                &settings(&format!(
                    "underline_offset {offset}; underline_thickness {thickness};"
                )),
                1.0,
                1.0,
            );
            let update = prepare_fonts(&active, &requested).unwrap();
            apply_fonts(&mut active, &mut cache, &mut retained, requested, update);
            let live = font_pixels(renderer, &mut retained, &state, &mut cache);
            assert!(retained.rebuilt_rows().is_empty());
            assert_eq!(retained.rebuilt_solid_rows(), &[0]);
            counts.push(dotted_count(&retained));
            for column in [0, 5] {
                let x = column * metrics.width + metrics.stroke;
                assert_eq!(
                    baseline_offset_atlas_retry_pixel(&live, x, box_top),
                    box_color
                );
                assert_eq!(baseline_offset_atlas_retry_pixel(&live, x, y), line_color);
            }
            assert_ne!(live, previous);
            previous = live.clone();
            expected_frames.push((active.clone(), live));
        }
        assert!(
            counts.windows(2).any(|pair| pair[0] != pair[1]),
            "{counts:?}"
        );
        for (options, warm) in expected_frames {
            assert_eq!(
                warm,
                font_pixels(
                    renderer,
                    &mut RetainedScene::new(),
                    &state,
                    &mut fixture_cache(&options)
                )
            );
        }
    });
}

#[test]
fn cursor_trail_blends_gradient_in_cursor_color_and_clears_when_settled() {
    use crate::emulation::color::Paints;
    use crate::emulation::screen_buffer::{CursorShape, TermSize};
    use crate::render::cursor_trail::{CursorSnapshot, CursorTrail, TrailMesh, TRAIL_DURATION};
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
    use crate::testing::painter::Painter;
    use crate::window::effective_font_options;
    use std::time::Instant;
    use yinz_types::input::native_terminal::TerminalConfig;

    with_renderer(|renderer| {
        let options = effective_font_options(
            &TerminalConfig {
                system_fonts: Some(false),
                ..TerminalConfig::default()
            },
            1.0,
            1.0,
        );
        let mut cache = fixture_cache(&options);
        let metrics = cache.metrics();
        let state = Painter::state(10, 40, |p| {
            p.text(2, 20, "█");
            p.cursor(2, 20, CursorShape::Block);
        });
        let cursor_rgb = [0, 200, 255];
        let paints = Paints {
            background: [0, 0, 0],
            foreground: [220, 220, 220],
            cursor: Some(cursor_rgb),
            ..Paints::default()
        };
        let mut retained = RetainedScene::new();
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            &mut cache,
        );

        let start = Instant::now();
        let grid = TermSize { rows: 10, cols: 40 };
        let mut trail = CursorTrail::default();
        let mut mesh = TrailMesh::default();
        trail.observe(
            CursorSnapshot {
                row: 2,
                col: 1,
                cols: 1,
                visible: true,
                shape: CursorShape::Block,
                color: cursor_rgb,
            },
            grid,
            metrics,
            true,
            start,
        );
        trail.observe(
            CursorSnapshot {
                row: 2,
                col: 20,
                cols: 1,
                visible: true,
                shape: CursorShape::Block,
                color: cursor_rgb,
            },
            grid,
            metrics,
            true,
            start,
        );
        assert!(trail.sample(start, &mut mesh));

        renderer.draw_retained(
            &retained,
            cache.atlases(),
            (768, 384),
            Frame {
                trail: Some(&mesh),
                ..Default::default()
            },
        );
        let with_trail = read_framebuffer(renderer);

        let mid_y = 2 * metrics.height + metrics.height / 2;
        let near_tail = baseline_offset_atlas_retry_pixel(&with_trail, 4 * metrics.width, mid_y);
        let near_head = baseline_offset_atlas_retry_pixel(&with_trail, 18 * metrics.width, mid_y);
        let cursor_glyph = baseline_offset_atlas_retry_pixel(
            &with_trail,
            20 * metrics.width + metrics.width / 2,
            mid_y,
        );
        let outside =
            baseline_offset_atlas_retry_pixel(&with_trail, 10 * metrics.width, 6 * metrics.height);

        // Trail tints strictly in the cursor color (red == 0, blue > green > 0) and grows brighter toward head.
        assert_eq!(near_tail[0], 0);
        assert_eq!(near_head[0], 0);
        assert!(
            near_head[2] > near_tail[2] && near_tail[2] > 0,
            "expected brightness gradient along trail: tail={near_tail:?} head={near_head:?}"
        );
        assert!(
            near_head[1] > near_tail[1] && near_tail[1] > 0,
            "expected green channel gradient: tail={near_tail:?} head={near_head:?}"
        );
        // The inverted glyph inside the destination Block cursor renders on top of the trail,
        // staying pure background black rather than washed out by PEAK_ALPHA * cursor_rgb.
        assert_eq!(
            cursor_glyph,
            [0, 0, 0, 255],
            "destination block cursor glyph should remain crisp over the trail"
        );
        assert_eq!(
            outside,
            [0, 0, 0, 255],
            "pixels outside trail stay untouched"
        );

        // A pane's opaque background covers the right half of the sweep.
        // Both halves should have exactly the same gradient as the base grid.
        let left = (10 * metrics.width) as i32;
        let panes = PanePass {
            atlases: vec![cache.atlases()],
            layers: vec![PaneLayer {
                atlas: 0,
                rows: &[],
                fill: vec![crate::render::scene::Rect {
                    x: 0,
                    y: 0,
                    width: 10 * metrics.width,
                    height: 384,
                    color: [0, 0, 0],
                }],
                lines: vec![],
                origin: (left, 0),
                regions: vec![PixelRect {
                    left,
                    top: 0,
                    right: 2 * left,
                    bottom: 384,
                }],
                bar: None,
            }],
        };
        renderer.draw_retained(
            &retained,
            cache.atlases(),
            (768, 384),
            Frame {
                trail: Some(&mesh),
                panes: Some(&panes),
                ..Default::default()
            },
        );
        let mixed = read_framebuffer(renderer);
        for column in [4, 18, 20] {
            let x = column * metrics.width + metrics.width / 2;
            assert_eq!(
                baseline_offset_atlas_retry_pixel(&mixed, x, mid_y),
                baseline_offset_atlas_retry_pixel(&with_trail, x, mid_y)
            );
        }

        // Once settled, drawing without a trail restores the clean background.
        assert!(!trail.sample(start + TRAIL_DURATION, &mut mesh));
        renderer.draw_retained(&retained, cache.atlases(), (768, 384), Frame::default());
        let settled = read_framebuffer(renderer);
        assert_eq!(
            baseline_offset_atlas_retry_pixel(&settled, 18 * metrics.width, mid_y),
            [0, 0, 0, 255]
        );
    });
}

#[test]
fn extended_padding_pixels_follow_edge_cells_under_the_notice() {
    use crate::emulation::color::Paints;
    use crate::render::scene::{
        notice_scene, padding_rects, BlinkPhase, CursorOptions, Margins, Notice, SceneInputs,
        Transparency,
    };
    use crate::testing::painter::Painter;
    use crate::text::font::FontOptions;
    use yinz_types::input::native_terminal::OpacityMode;
    use yinz_types::structured_render::WireColor;

    with_renderer(|renderer| {
        let (red, green, blue) = ([200, 0, 0], [0, 200, 0], [0, 0, 200]);
        let rgb = |[r, g, b]: [u8; 3]| WireColor::Rgb(r, g, b).pack();
        let state = Painter::state(2, 6, |p| {
            p.styled(0, 0, " ", |cell| cell.bg = rgb(red));
            p.styled(0, 5, " ", |cell| cell.bg = rgb(green));
            p.styled(1, 5, " ", |cell| cell.bg = rgb(blue));
        });
        let paints = Paints::default();
        let mut cache = fixture_cache(&FontOptions::default());
        let metrics = cache.metrics();
        let (w, h) = (metrics.width, metrics.height);
        let target = (768, 384);
        let origin = (13, 9);
        let margins = Margins {
            left: 13,
            top: 9,
            right: target.0 - 13 - 6 * w,
            bottom: target.1 - 9 - 2 * h,
        };
        let mut retained = RetainedScene::new();
        let draw = |renderer: &mut Renderer,
                    retained: &mut RetainedScene,
                    cache: &mut crate::render::atlas::GlyphCache,
                    transparency: Transparency,
                    notice: Option<&crate::render::scene::RowScene>| {
            retained.set_transparency(transparency);
            retained.refresh(
                SceneInputs {
                    state: &state,
                    phase: BlinkPhase::On,
                    paints: &paints,
                    cursor: CursorOptions::default(),
                    hovered_link: None,
                    preedit: None,
                },
                cache,
            );
            let rects = padding_rects(&state, &paints, metrics, transparency, margins);
            renderer.draw_retained(
                retained,
                cache.atlases(),
                target,
                Frame {
                    origin,
                    margins: &rects,
                    notice,
                    ..Default::default()
                },
            );
            read_framebuffer(renderer)
        };
        let px = |pixels: &[u8], x: u32, y: u32| baseline_offset_atlas_retry_pixel(pixels, x, y);
        let (row0, row1) = (9 + h / 2, 9 + h + h / 2);
        let (col0, col2, col5) = (13 + w / 2, 13 + 2 * w + w / 2, 13 + 5 * w + w / 2);
        let (far_x, far_y) = (target.0 - 1, target.1 - 1);

        let opaque = draw(
            renderer,
            &mut retained,
            &mut cache,
            Transparency::OPAQUE,
            None,
        );
        let with_alpha = |[r, g, b]: [u8; 3]| [r, g, b, 255];
        let clear = with_alpha(paints.background);
        assert_eq!(px(&opaque, col0, row0), with_alpha(red), "grid cell");
        assert_eq!(px(&opaque, 5, row0), with_alpha(red), "left padding");
        assert_eq!(px(&opaque, 0, 0), with_alpha(red), "top-left corner");
        assert_eq!(px(&opaque, col0, 2), with_alpha(red), "top padding");
        assert_eq!(px(&opaque, col5, 0), with_alpha(green), "top padding");
        assert_eq!(
            px(&opaque, far_x, row0),
            with_alpha(green),
            "right remainder"
        );
        assert_eq!(
            px(&opaque, far_x, row1),
            with_alpha(blue),
            "right remainder"
        );
        assert_eq!(
            px(&opaque, col5, far_y),
            with_alpha(blue),
            "bottom remainder"
        );
        assert_eq!(
            px(&opaque, far_x, far_y),
            with_alpha(blue),
            "bottom-right corner"
        );
        assert_eq!(px(&opaque, 0, far_y), clear, "default edge stays clear");
        assert_eq!(px(&opaque, col2, far_y), clear, "default edge stays clear");
        assert_eq!(px(&opaque, 5, row1), clear, "default edge stays clear");

        // See-through padding matches the grid: default edges keep the clear,
        // explicit backgrounds paint exactly like their cells.
        let see_through = Transparency {
            opacity: 0.5,
            mode: OpacityMode::Background,
        };
        let faded = draw(renderer, &mut retained, &mut cache, see_through, None);
        let default_cell = px(&faded, col2, row1);
        assert_eq!(px(&faded, 0, far_y), default_cell);
        assert_eq!(px(&faded, 5, row1), default_cell);
        let red_cell = px(&faded, col0, row0);
        assert_ne!(red_cell, default_cell);
        assert_eq!(px(&faded, 5, row0), red_cell);
        assert_eq!(px(&faded, 0, 0), red_cell);

        // A notice wider than the grid covers the right padding.
        let notice = notice_scene(
            Notice::Text("Could not switch to destination. Esc dismisses."),
            &mut cache,
            target,
            origin,
            Margins::default(),
        );
        let panel = notice.rects[0];
        let probe = (13 + 6 * w + 3, (9 + panel.y + 1) as u32);
        assert!(
            (origin.0 + panel.x + panel.width as i32) as u32 > probe.0,
            "{panel:?}"
        );
        assert_eq!(px(&opaque, probe.0, probe.1), with_alpha(green));
        let shown = draw(
            renderer,
            &mut retained,
            &mut cache,
            Transparency::OPAQUE,
            Some(&notice),
        );
        assert_eq!(px(&shown, probe.0, probe.1), [35, 29, 23, 255]);
        assert_eq!(px(&shown, far_x, row1), with_alpha(blue));
    });
}

#[test]
fn opacity_modes_apply_alpha_per_layer() {
    use crate::emulation::color::Paints;
    use crate::emulation::screen_buffer::{CursorShape, TermSize};
    use crate::render::cursor_trail::{CursorSnapshot, CursorTrail, TrailMesh};
    use crate::render::scene::{
        notice_scene, padding_rects, BlinkPhase, CursorOptions, Margins, Notice, Rect, SceneInputs,
        Transparency,
    };
    use crate::render::scroll_animation::ScrollLayer;
    use crate::testing::painter::{residency, Painter, Place};
    use crate::window::effective_font_options;
    use std::time::Instant;
    use yinz_types::input::native_terminal::{OpacityMode, TerminalConfig};
    use yinz_types::structured_render::WireColor;

    with_renderer(|renderer| {
        let options = effective_font_options(
            &TerminalConfig {
                system_fonts: Some(false),
                ..TerminalConfig::default()
            },
            1.0,
            1.0,
        );
        let mut cache = fixture_cache(&options);
        let metrics = cache.metrics();
        let (w, h) = (metrics.width, metrics.height);
        let (red, green) = ([200, 0, 0], [0, 200, 0]);
        let (below_background, below_text, above_text) =
            ([250, 120, 0, 255], [120, 0, 250, 255], [0, 250, 250, 255]);
        let rgb = |[r, g, b]: [u8; 3]| WireColor::Rgb(r, g, b).pack();
        let state = Painter::state(4, 12, |p| {
            p.text(0, 0, "█");
            p.styled(0, 6, " ", |cell| cell.bg = rgb(red));
            // The right edge extends into the padding.
            p.styled(0, 11, " ", |cell| cell.bg = rgb(green));
            p.cursor(2, 2, CursorShape::Block);
            p.graphics(&[
                residency(1, 4, 4, below_background),
                residency(2, 4, 4, below_text),
                residency(3, 4, 4, above_text),
                Place::of(1, 4, 4).at(3, 0).depth(i32::MIN).record(),
                Place::of(2, 4, 4).at(3, 3).depth(-1).record(),
                Place::of(3, 4, 4).at(3, 6).depth(1).record(),
            ]);
        });
        let paints = Paints {
            background: [40, 40, 40],
            foreground: [220, 220, 220],
            cursor: Some([0, 200, 250]),
            ..Paints::default()
        };
        let target = (768, 384);
        let origin = (13, 9);
        let margins = Margins {
            left: 13,
            top: 9,
            right: target.0 - 13 - 12 * w,
            bottom: target.1 - 9 - 4 * h,
        };
        // An active trail from column 10 back to the cursor on row 2.
        let grid = TermSize { rows: 4, cols: 12 };
        let start = Instant::now();
        let mut trail = CursorTrail::default();
        let mut mesh = TrailMesh::default();
        for col in [10, 2] {
            trail.observe(
                CursorSnapshot {
                    row: 2,
                    col,
                    cols: 1,
                    visible: true,
                    shape: CursorShape::Block,
                    color: [0, 200, 250],
                },
                grid,
                metrics,
                true,
                start,
            );
        }
        assert!(trail.sample(start, &mut mesh));
        let layer = ScrollLayer {
            rects: vec![Rect {
                x: (4 * w) as i32,
                y: h as i32,
                width: w,
                height: h,
                color: [250, 0, 150],
            }],
            ..Default::default()
        };
        let notice = notice_scene(
            Notice::Text("Could not switch to destination. Esc dismisses."),
            &mut cache,
            target,
            origin,
            Margins::default(),
        );
        let mut retained = RetainedScene::new();
        let plain = Frame::default();
        let diagnostic = Frame {
            notice: Some(&notice),
            ..plain
        };
        let splash = Frame {
            splash: Some(&notice),
            ..plain
        };
        let mut draw = |transparency: Transparency, overlay: Frame| {
            retained.set_transparency(transparency);
            retained.refresh(
                SceneInputs {
                    state: &state,
                    phase: BlinkPhase::On,
                    paints: &paints,
                    cursor: CursorOptions::default(),
                    hovered_link: None,
                    preedit: None,
                },
                &mut cache,
            );
            let rects = padding_rects(&state, &paints, metrics, transparency, margins);
            renderer.draw_retained(
                &retained,
                cache.atlases(),
                target,
                Frame {
                    origin,
                    margins: &rects,
                    layer: Some(&layer),
                    trail: Some(&mesh),
                    ..overlay
                },
            );
            read_framebuffer(renderer)
        };
        let px = |pixels: &[u8], x: u32, y: u32| baseline_offset_atlas_retry_pixel(pixels, x, y);
        let cell = |row: u32, col: u32| (13 + col * w + w / 2, 9 + row * h + h / 2);
        let image = |col: u32| (13 + col * w + 1, 9 + 3 * h + 1);
        let probes = [
            ("text ink", cell(0, 0)),
            ("explicit background", cell(0, 6)),
            ("default background", cell(1, 9)),
            ("cursor", cell(2, 2)),
            ("cursor trail", cell(2, 6)),
            ("image below backgrounds", image(0)),
            ("image below text", image(3)),
            ("image above text", image(6)),
            ("extend padding", (target.0 - 2, 9 + h / 2)),
            ("default padding", (3, 9 + h + h / 2)),
            ("overlay layer", cell(1, 4)),
        ];
        let panel = notice.rects[0];
        let notice_probe = (
            (origin.0 + panel.x + 1) as u32,
            (origin.1 + panel.y + 1) as u32,
        );

        let opaque = draw(Transparency::OPAQUE, plain);
        let clear = [40, 40, 40, 255];
        let expected = [
            ("text ink", [220, 220, 220, 255]),
            ("explicit background", [200, 0, 0, 255]),
            ("default background", clear),
            ("cursor", [0, 200, 250, 255]),
            ("image below backgrounds", below_background),
            ("image below text", below_text),
            ("image above text", above_text),
            ("extend padding", [0, 200, 0, 255]),
            ("default padding", clear),
            ("overlay layer", [250, 0, 150, 255]),
        ];
        for (name, at) in probes {
            if let Some((_, color)) = expected.iter().find(|(probe, _)| *probe == name) {
                assert_eq!(px(&opaque, at.0, at.1), *color, "opaque {name}");
            }
        }
        let trail_pixel = px(&opaque, cell(2, 6).0, cell(2, 6).1);
        assert_ne!(trail_pixel, clear, "the trail is drawn at its probe");
        let opaque_notice = draw(Transparency::OPAQUE, diagnostic);
        assert_eq!(
            px(&opaque_notice, notice_probe.0, notice_probe.1),
            [35, 29, 23, 255]
        );

        let mode = |opacity, mode| Transparency { opacity, mode };
        // Opacity 1 is opaque in either mode.
        for full in [
            mode(1.0, OpacityMode::Everything),
            mode(1.0, OpacityMode::Background),
        ] {
            assert_eq!(draw(full, plain), opaque, "{full:?}");
            assert_eq!(draw(full, diagnostic), opaque_notice, "{full:?}");
        }

        // Background mode: only the default background and default padding
        // show through; every other layer stays solid.
        let background = draw(mode(0.5, OpacityMode::Background), plain);
        let see_through = px(&background, cell(1, 9).0, cell(1, 9).1);
        let has_alpha = see_through[3] < 255;
        for channel in 0..3 {
            assert!(see_through[channel].abs_diff(20) <= 1, "{see_through:?}");
        }
        for (name, at) in probes {
            let (before, after) = (px(&opaque, at.0, at.1), px(&background, at.0, at.1));
            match name {
                "default background" | "default padding" => {
                    assert_eq!(after, see_through, "background {name}");
                },
                // The trail blends over the see-through clear.
                "cursor trail" => {},
                _ => assert_eq!(after, before, "background {name}"),
            }
        }

        // Everything mode: every layer, including padding, the trail and the
        // overlay layer, is scaled evenly by the opacity.
        let everything = draw(mode(0.5, OpacityMode::Everything), plain);
        for (name, at) in probes {
            let (before, after) = (px(&opaque, at.0, at.1), px(&everything, at.0, at.1));
            let channels = if has_alpha { 4 } else { 3 };
            for channel in 0..channels {
                let scaled = f32::from(before[channel]) * 0.5;
                assert!(
                    (f32::from(after[channel]) - scaled).abs() <= 1.0,
                    "everything {name}: {before:?} -> {after:?}"
                );
            }
        }

        let startup = draw(mode(0.5, OpacityMode::Everything), splash);
        let sample = px(&startup, notice_probe.0, notice_probe.1);
        for (actual, expected) in
            sample
                .into_iter()
                .zip([18, 15, 12, if has_alpha { 128 } else { 255 }])
        {
            assert!(actual.abs_diff(expected) <= 1, "splash pixel {sample:?}");
        }

        // The Yinz switch notice is drawn after the fade and stays solid in
        // every mode, so failure guidance remains readable.
        for transparency in [
            mode(0.5, OpacityMode::Background),
            mode(0.5, OpacityMode::Everything),
        ] {
            assert_eq!(
                px(
                    &draw(transparency, diagnostic),
                    notice_probe.0,
                    notice_probe.1
                ),
                [35, 29, 23, 255],
                "{transparency:?}"
            );
        }
    });
}

/// Notch mode draws the first row centred in the band and every other row below it: the
/// band around the first row shows the window background, and the first row's ordinary slot
/// at the frame origin (still inside the band) is clipped away.
#[test]
fn notch_band_draws_the_first_row_in_the_band_and_the_rest_below_it() {
    use crate::testing::painter::Painter;
    use crate::text::font::FontOptions;
    use yinz_types::structured_render::WireColor;

    with_renderer(|renderer| {
        let state = Painter::state(3, 4, |p| {
            for col in 0..4 {
                let text = if col == 3 { "g" } else { " " };
                p.styled(0, col, text, |cell| {
                    cell.bg = WireColor::Rgb(200, 0, 0).pack();
                });
                p.styled(1, col, text, |cell| {
                    cell.bg = WireColor::Rgb(0, 0, 200).pack();
                });
            }
        });
        let mut cache = fixture_cache(&FontOptions::default());
        let mut retained = RetainedScene::new();
        let plain = font_pixels(renderer, &mut retained, &state, &mut cache);
        let cell = cache.metrics().height as i32;
        let pixel = |pixels: &[u8], y: i32| baseline_offset_atlas_retry_pixel(pixels, 2, y as u32);
        let red = pixel(&plain, cell / 2);
        let blue = pixel(&plain, cell + cell / 2);
        let background = pixel(&plain, 3 * cell + cell / 2);
        assert_ne!(red, blue);
        assert_ne!(red, background);

        let band = 2 * cell + 6;
        let row_y = (band - cell) / 2;
        renderer.draw_retained(
            &retained,
            cache.atlases(),
            (768, 384),
            Frame {
                origin: (0, band - cell),
                band: Some(Band {
                    origin: (0, row_y),
                    height: band as u32,
                    rows: 1,
                    cell: cell as u32,
                    pitch: cell as u32,
                    crop: 0,
                }),
                ..Default::default()
            },
        );
        let banded = read_framebuffer(renderer);
        assert_eq!(pixel(&banded, 0), background, "band above the first row");
        assert_eq!(pixel(&banded, row_y), red, "first row's top");
        assert_eq!(pixel(&banded, row_y + cell - 1), red, "first row's bottom");
        assert_eq!(
            pixel(&banded, row_y + cell),
            background,
            "band below the first row"
        );
        assert_eq!(
            pixel(&banded, band - 1),
            background,
            "the first row's clipped slot"
        );
        assert_eq!(pixel(&banded, band), blue, "second row at the band's edge");
        assert_eq!(pixel(&banded, band + cell - 1), blue);
        assert_eq!(pixel(&banded, band + cell), background, "third row");

        // Two rows fit in this band, so both are drawn in it and the third one below it.
        let row_y = (band - 2 * cell) / 2;
        renderer.draw_retained(
            &retained,
            cache.atlases(),
            (768, 384),
            Frame {
                origin: (0, band - 2 * cell),
                band: Some(Band {
                    origin: (0, row_y),
                    height: band as u32,
                    rows: 2,
                    cell: cell as u32,
                    pitch: cell as u32,
                    crop: 0,
                }),
                ..Default::default()
            },
        );
        let banded = read_framebuffer(renderer);
        assert_eq!(pixel(&banded, row_y - 1), background, "above both rows");
        assert_eq!(pixel(&banded, row_y), red);
        assert_eq!(pixel(&banded, row_y + cell - 1), red);
        assert_eq!(pixel(&banded, row_y + cell), blue);
        assert_eq!(pixel(&banded, row_y + 2 * cell - 1), blue);
        assert_eq!(pixel(&banded, band - 1), background, "below both rows");
        assert_eq!(pixel(&banded, band), background, "third row");

        // Two rows closer together than cells: each shows the middle of its cell.
        let (pitch, crop) = (cell - 4, 2);
        let band = 2 * pitch;
        renderer.draw_retained(
            &retained,
            cache.atlases(),
            (768, 384),
            Frame {
                origin: (0, band - 2 * cell),
                band: Some(Band {
                    origin: (0, 0),
                    height: band as u32,
                    rows: 2,
                    cell: cell as u32,
                    pitch: pitch as u32,
                    crop: crop as u32,
                }),
                ..Default::default()
            },
        );
        let banded = read_framebuffer(renderer);
        assert_eq!(pixel(&banded, 0), red);
        assert_eq!(pixel(&banded, pitch - 1), red);
        assert_eq!(pixel(&banded, pitch), blue);
        assert_eq!(pixel(&banded, band - 1), blue);
        assert_eq!(pixel(&banded, band), background, "third row");
        // The letters move with their cells.
        let width = cache.metrics().width;
        for (row, x) in [0, 1]
            .into_iter()
            .flat_map(|row| (3 * width..4 * width).map(move |x| (row, x)))
        {
            for y in 0..pitch {
                assert_eq!(
                    baseline_offset_atlas_retry_pixel(&banded, x, (row * pitch + y) as u32),
                    baseline_offset_atlas_retry_pixel(&plain, x, (row * cell + crop + y) as u32),
                    "row {row}, {x}, {y}"
                );
            }
        }
        let band = 2 * cell + 6;
        let row_y = (band - cell) / 2;

        // A notice starts below the band, where the notch cannot hide its first line.
        let frame_band = Band {
            origin: (0, row_y),
            height: band as u32,
            rows: 1,
            cell: cell as u32,
            pitch: cell as u32,
            crop: 0,
        };
        let notice = crate::render::scene::notice_scene(
            crate::render::scene::Notice::Text("notice"),
            &mut cache,
            (768, 384),
            frame_band.notice_origin(),
            crate::render::scene::Margins::default(),
        );
        renderer.draw_retained(
            &retained,
            cache.atlases(),
            (768, 384),
            Frame {
                origin: (0, band - cell),
                band: Some(frame_band),
                notice: Some(&notice),
                ..Default::default()
            },
        );
        let noticed = read_framebuffer(renderer);
        assert_eq!(pixel(&noticed, row_y), red, "the band keeps the first row");
        assert_eq!(pixel(&noticed, band - 1), background, "nothing in the band");
        assert_eq!(pixel(&noticed, band), [35, 29, 23, 255], "notice's top");
        // The scissor is off again: an ordinary frame matches the first one.
        assert_eq!(
            draw_and_read(renderer, &retained, cache.atlases(), (768, 384)),
            plain
        );
    });
}

/// A base grid of 14 by 6 cells full of text, with a framed pane whose content also has its own
/// compact cells.
struct CompactPaneScene {
    base: crate::emulation::terminal::TerminalState,
    normal: crate::render::atlas::GlyphCache,
    compact: crate::render::atlas::GlyphCache,
    geometry: yinz_types::structured_render::GeometryRecord,
    transparency: crate::render::scene::Transparency,
}

impl CompactPaneScene {
    /// The pane's first cell and size, without its one-cell frame.
    const CONTENT: (u32, u32, u32, u32) = (5, 1, 7, 4);

    fn new() -> Self {
        Self::sized(crate::text::font::FontOptions::default().size)
    }

    fn sized(size: f32) -> Self {
        use crate::testing::painter::Painter;
        use crate::text::font::FontOptions;
        use yinz_types::structured_render::{GeometryRecord, PaneRect};
        let options = FontOptions {
            size,
            ..FontOptions::default()
        };
        let base = Painter::state(6, 14, |p| {
            for row in 0..6 {
                p.text(row, 0, "MMMMMMMMMMMMMM");
            }
        });
        Self {
            base,
            normal: fixture_cache(&options),
            compact: fixture_cache(&FontOptions {
                size: options.size * 0.8,
                ..options
            }),
            geometry: GeometryRecord {
                panes: vec![PaneRect {
                    x: 4,
                    y: 0,
                    cols: 9,
                    rows: 6,
                    top: 1,
                    bottom: 1,
                    left: 1,
                    right: 1,
                    ..Default::default()
                }],
            },
            transparency: crate::render::scene::Transparency::OPAQUE,
        }
    }

    /// The pane's content in pixels, below `header` rows, as (left, top, right, bottom).
    fn area(&self, header: u32) -> (u32, u32, u32, u32) {
        let (w, h) = (self.normal.metrics().width, self.normal.metrics().height);
        let (x, y, cols, rows) = Self::CONTENT;
        (x * w, (y + header) * h, (x + cols) * w, (y + rows) * h)
    }

    /// How many whole compact cells fit below `header` rows.
    fn compact_size(&self, header: u32) -> (usize, usize) {
        let (left, top, right, bottom) = self.area(header);
        let metrics = self.compact.metrics();
        (
            ((right - left) / metrics.width) as usize,
            ((bottom - top) / metrics.height) as usize,
        )
    }

    /// Draw the frame, with the pane's own cells over it when there are any.
    fn draw(
        &mut self,
        renderer: &mut Renderer,
        retained: &mut RetainedScene,
        pane: Option<(&crate::emulation::terminal::TerminalState, u8)>,
    ) -> Vec<u8> {
        use crate::emulation::color::Paints;
        use crate::render::scene::{
            padding_rects, BlinkPhase, CursorOptions, HeldOut, Margins, SceneInputs,
        };
        fn inputs<'a>(
            state: &'a crate::emulation::terminal::TerminalState,
            paints: &'a Paints,
        ) -> SceneInputs<'a> {
            SceneInputs {
                state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            }
        }
        let paints = Paints::default();
        let held =
            pane.map(|(_, header)| HeldOut::below_header(&self.geometry, 0, header).unwrap());
        retained.set_transparency(self.transparency);
        retained.set_held_out(held.iter().cloned().collect());
        retained.refresh(inputs(&self.base, &paints), &mut self.normal);
        let mut own = RetainedScene::new();
        own.set_transparency(self.transparency);
        if let Some((state, _)) = pane {
            own.refresh(inputs(state, &paints), &mut self.compact);
        }
        let pass = pane.zip(held).map(|((state, header), held)| {
            let (left, top, right, bottom) = self.area(header.into());
            let metrics = self.compact.metrics();
            let size = state.size();
            PanePass {
                atlases: vec![self.compact.atlases()],
                layers: vec![PaneLayer {
                    atlas: 0,
                    rows: own.rows(),
                    fill: padding_rects(
                        state,
                        &paints,
                        metrics,
                        self.transparency,
                        Margins {
                            left: 0,
                            top: 0,
                            right: right - left - size.cols as u32 * metrics.width,
                            bottom: bottom - top - size.rows as u32 * metrics.height,
                        },
                    ),
                    origin: (left as i32, top as i32),
                    regions: held.regions(self.normal.metrics()),
                    lines: vec![],
                    bar: None,
                }],
            }
        });
        renderer.draw_retained(
            retained,
            self.normal.atlases(),
            (768, 384),
            Frame {
                panes: pass.as_ref(),
                ..Default::default()
            },
        );
        read_framebuffer(renderer)
    }
}

fn compact_pane_filled(
    size: (usize, usize),
    colors: impl Fn(usize, usize) -> [u8; 3],
) -> crate::emulation::terminal::TerminalState {
    use yinz_types::structured_render::WireColor;
    crate::testing::painter::Painter::state(size.1, size.0, |p| {
        for row in 0..size.1 {
            for col in 0..size.0 {
                let [r, g, b] = colors(row, col);
                p.styled(row, col, " ", |cell| {
                    cell.bg = WireColor::Rgb(r, g, b).pack()
                });
            }
        }
    })
}

/// Pixels that differ between two draws, as (x, y).
fn compact_pane_changes(a: &[u8], b: &[u8]) -> Vec<(u32, u32)> {
    (0..384)
        .flat_map(|y| (0..768).map(move |x| (x, y)))
        .filter(|(x, y)| {
            baseline_offset_atlas_retry_pixel(a, *x, *y)
                != baseline_offset_atlas_retry_pixel(b, *x, *y)
        })
        .collect()
}

#[test]
fn compact_pane_draws_its_last_column_and_nothing_outside_its_content() {
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::new();
        let mut retained = RetainedScene::new();
        let plain = scene.draw(renderer, &mut retained, None);
        let (blue, green) = ([0, 0, 200], [0, 200, 0]);
        for header in [0u8, 1] {
            let (cols, rows) = scene.compact_size(header.into());
            assert!(cols > CompactPaneScene::CONTENT.2 as usize);
            let own = compact_pane_filled((cols, rows), |row, col| {
                if col + 1 == cols || row + 1 == rows {
                    blue
                } else {
                    green
                }
            });
            let drawn = scene.draw(renderer, &mut retained, Some((&own, header)));
            let (left, top, right, bottom) = scene.area(header.into());
            let (w, h) = (
                scene.compact.metrics().width,
                scene.compact.metrics().height,
            );
            let pixel = |x, y| baseline_offset_atlas_retry_pixel(&drawn, x, y);
            let color = |[r, g, b]: [u8; 3]| [r, g, b, 255];
            assert_eq!(pixel(left, top), color(green));
            assert_eq!(pixel(left + (cols as u32 - 1) * w - 1, top), color(green));
            assert_eq!(pixel(left + (cols as u32 - 1) * w, top), color(blue));
            assert_eq!(pixel(left, top + (rows as u32 - 1) * h), color(blue));
            // The neighbour, the pane's frame and its header rows keep every pixel.
            for (x, y) in compact_pane_changes(&plain, &drawn) {
                assert!(
                    (left..right).contains(&x) && (top..bottom).contains(&y),
                    "{x},{y} changed outside the content"
                );
            }
        }
        // Back at the normal size, the frame is exactly what it was.
        let reset = scene.draw(renderer, &mut retained, None);
        assert_eq!(compact_pane_changes(&plain, &reset), []);
    });
}

#[test]
fn compact_pane_stays_below_a_popup() {
    use yinz_types::structured_render::{PaneRect, PANE_POPUP};
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::new();
        let mut retained = RetainedScene::new();
        let plain = scene.draw(renderer, &mut retained, None);
        scene.geometry.panes.push(PaneRect {
            x: 7,
            y: 2,
            cols: 3,
            rows: 2,
            flags: PANE_POPUP,
            ..Default::default()
        });
        let own = compact_pane_filled(scene.compact_size(0), |_, _| [0, 200, 0]);
        let drawn = scene.draw(renderer, &mut retained, Some((&own, 0)));
        let (left, top, right, bottom) = scene.area(0);
        let (w, h) = (scene.normal.metrics().width, scene.normal.metrics().height);
        for y in top..bottom {
            for x in left..right {
                let pixel = baseline_offset_atlas_retry_pixel(&drawn, x, y);
                if (7 * w..10 * w).contains(&x) && (2 * h..4 * h).contains(&y) {
                    let popup = baseline_offset_atlas_retry_pixel(&plain, x, y);
                    assert_eq!(pixel, popup, "popup at {x},{y}");
                } else {
                    assert_eq!(pixel, [0, 200, 0, 255], "pane at {x},{y}");
                }
            }
        }
    });
}

#[test]
fn compact_pane_over_a_transparent_background_shows_no_text_twice() {
    use yinz_types::input::native_terminal::OpacityMode;
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::new();
        scene.transparency = crate::render::scene::Transparency {
            opacity: 0.5,
            mode: OpacityMode::Background,
        };
        let mut retained = RetainedScene::new();
        let plain = scene.draw(renderer, &mut retained, None);
        // Below the last row nothing is drawn: this is the see-through background.
        let background = baseline_offset_atlas_retry_pixel(&plain, 2, 380);
        assert!(background[3] < 255);
        let (cols, rows) = scene.compact_size(0);
        let own = crate::testing::painter::Painter::state(rows, cols, |p| {
            p.text(0, cols - 1, "M");
        });
        let drawn = scene.draw(renderer, &mut retained, Some((&own, 0)));
        let (left, top, right, bottom) = scene.area(0);
        let metrics = scene.compact.metrics();
        let glyph = (
            left + (cols as u32 - 1) * metrics.width - 1,
            top + metrics.height,
        );
        let mut ink = 0;
        for y in top..bottom {
            for x in left..right {
                if baseline_offset_atlas_retry_pixel(&drawn, x, y) == background {
                    continue;
                }
                // Only the pane's one character may differ: the frame's text is gone.
                assert!(x >= glyph.0 && y < glyph.1, "ink at {x},{y}");
                ink += 1;
            }
        }
        assert!(ink > 0);
    });
}

#[test]
fn compact_pane_follows_the_first_row_into_a_notch_band() {
    use yinz_types::structured_render::PaneRect;
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::new();
        // Without a frame, so the content starts in the grid's first row.
        scene.geometry.panes[0] = PaneRect {
            x: 5,
            y: 0,
            cols: 7,
            rows: 5,
            top: 0,
            bottom: 0,
            left: 0,
            right: 0,
            ..Default::default()
        };
        let row = scene.normal.metrics().height;
        let (left, _, right, bottom) = scene.area(0);
        let metrics = scene.compact.metrics();
        let size = ((right - left) / metrics.width, bottom / metrics.height);
        let own = compact_pane_filled((size.0 as usize, size.1 as usize), |_, _| [0, 200, 0]);
        let mut retained = RetainedScene::new();
        let band = Band {
            origin: (0, 3),
            height: row + 9,
            rows: 1,
            cell: row,
            pitch: row,
            crop: 0,
        };
        // `draw` places a pane by `CONTENT`, one row lower than this one is.
        let mut draw = |own: &crate::emulation::terminal::TerminalState, band: Option<Band>| {
            use crate::render::scene::{BlinkPhase, CursorOptions, HeldOut, SceneInputs};
            let paints = crate::emulation::color::Paints::default();
            let held = HeldOut::below_header(&scene.geometry, 0, 0).unwrap();
            retained.set_held_out(vec![held.clone()]);
            let inputs = |state| SceneInputs {
                state,
                phase: BlinkPhase::On,
                paints: &paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            };
            retained.refresh(inputs(&scene.base), &mut scene.normal);
            let mut cells = RetainedScene::new();
            cells.refresh(inputs(own), &mut scene.compact);
            let pass = PanePass {
                atlases: vec![scene.compact.atlases()],
                layers: vec![PaneLayer {
                    atlas: 0,
                    rows: cells.rows(),
                    fill: vec![],
                    origin: (left as i32, 0),
                    lines: vec![],
                    regions: held.regions(scene.normal.metrics()),
                    bar: None,
                }],
            };
            renderer.draw_retained(
                &retained,
                scene.normal.atlases(),
                (768, 384),
                Frame {
                    origin: band.map_or((0, 0), |band| {
                        (0, band.height as i32 - (band.rows * band.cell) as i32)
                    }),
                    band,
                    panes: Some(&pass),
                    ..Default::default()
                },
            );
            read_framebuffer(renderer)
        };
        let drawn = draw(&own, Some(band));
        let green = [0, 200, 0, 255];
        let pixel = |y| baseline_offset_atlas_retry_pixel(&drawn, left + 1, y);
        assert_ne!(pixel(2), green, "above the first row");
        assert_eq!(pixel(3), green, "the first row in the band");
        assert_eq!(pixel(3 + row - 1), green);
        assert_ne!(pixel(3 + row), green, "between the first row and the rest");
        assert_eq!(pixel(band.height), green, "the second row");
        assert_eq!(pixel(band.height + 2 * row), green);

        // Rows closer together than cells take the pane's cells with them.
        let striped = compact_pane_filled((size.0 as usize, size.1 as usize), |row, _| {
            [0, 20 * (row as u8 + 1), 0]
        });
        let tight = Band {
            origin: (0, 0),
            height: 2 * (row - 4),
            rows: 2,
            cell: row,
            pitch: row - 4,
            crop: 2,
        };
        let (plain, drawn) = (draw(&striped, None), draw(&striped, Some(tight)));
        let pixel = |frame: &[u8], y| baseline_offset_atlas_retry_pixel(frame, left + 1, y);
        for (at, y) in [0, 1]
            .into_iter()
            .flat_map(|at| (0..row - 4).map(move |y| (at, y)))
        {
            assert_eq!(
                pixel(&drawn, at * tight.pitch + y),
                pixel(&plain, at * row + tight.crop + y),
                "row {at}, {y}"
            );
        }
        for y in 0..row {
            assert_eq!(pixel(&drawn, tight.height + y), pixel(&plain, 2 * row + y));
        }
    });
}

/// A tab bar of text over the first `height` rows of a frame of `M`s, drawn with its own cells.
/// Returns the picture and where the rows went.
fn tab_bar_drawn(
    renderer: &mut Renderer,
    scene: &mut CompactPaneScene,
    bar: &crate::emulation::terminal::TerminalState,
    height: u16,
    band: Option<Band>,
    popup: bool,
) -> (Vec<u8>, BarRows) {
    title_drawn(renderer, scene, bar, height, band, popup, vec![])
}

/// The same with the lines of a pane title.
fn title_drawn(
    renderer: &mut Renderer,
    scene: &mut CompactPaneScene,
    bar: &crate::emulation::terminal::TerminalState,
    height: u16,
    band: Option<Band>,
    popup: bool,
    lines: Vec<crate::render::scene::Rect>,
) -> (Vec<u8>, BarRows) {
    use crate::render::bar_rows::{BarPlace, FrameGrid};
    use crate::render::scene::{BlinkPhase, CursorOptions, HeldOut, SceneInputs};
    use yinz_types::structured_render::{PaneRect, PANE_POPUP};
    let paints = crate::emulation::color::Paints::default();
    scene.geometry.panes = vec![PaneRect {
        cols: 14,
        rows: height,
        ..Default::default()
    }];
    if popup {
        scene.geometry.panes.push(PaneRect {
            x: 3,
            cols: 2,
            rows: 1,
            flags: PANE_POPUP,
            ..Default::default()
        });
    }
    let held = HeldOut::below_header(&scene.geometry, 0, 0).unwrap();
    let inputs = |state| SceneInputs {
        state,
        phase: BlinkPhase::On,
        paints: &paints,
        cursor: CursorOptions::default(),
        hovered_link: None,
        preedit: None,
    };
    let mut retained = RetainedScene::new();
    retained.set_transparency(scene.transparency);
    retained.set_held_out(vec![held.clone()]);
    retained.refresh(inputs(&scene.base), &mut scene.normal);
    let mut cells = RetainedScene::new();
    cells.set_transparency(scene.transparency);
    let origin = band.map_or((0, 0), |band| {
        (0, band.height as i32 - (band.rows * band.cell) as i32)
    });
    let compact = scene.compact.metrics();
    let rows = BarPlace {
        held: &held,
        rows: bar.size().rows,
        own: compact,
        text: scene.compact.text_span(),
        frame: FrameGrid {
            normal: scene.normal.metrics(),
            grid: scene.base.size(),
            window_width: 768,
            origin,
            band,
            margins: Default::default(),
            bottom_extra: 0,
        },
    }
    .rows();
    let bevelled = (0..bar.size().rows).any(|row| crate::render::scene::has_buttons(bar, row));
    let places = bevelled.then(|| rows.places(bar.size().cols, compact));
    let edges = crate::render::scene::ButtonEdges::default();
    cells.set_buttons(
        bevelled.then_some(edges),
        places.clone().unwrap_or_default(),
    );
    cells.refresh(inputs(bar), &mut scene.compact);
    let mut fill = rows.fill(bar, &paints, compact, scene.transparency, 768);
    fill.extend(crate::render::scene::placed_edges(
        bar,
        &paints,
        compact,
        edges,
        &places.unwrap_or_default(),
    ));
    let pass = PanePass {
        atlases: vec![scene.compact.atlases()],
        layers: vec![PaneLayer {
            atlas: 0,
            rows: cells.rows(),
            fill,
            origin: (0, 0),
            lines,
            regions: vec![],
            bar: Some(rows.clone()),
        }],
    };
    renderer.draw_retained(
        &retained,
        scene.normal.atlases(),
        (768, 384),
        Frame {
            origin,
            band,
            panes: Some(&pass),
            ..Default::default()
        },
    );
    (read_framebuffer(renderer), rows)
}

/// A tab over every row of the bar has edges where its colour ends on screen and nowhere inside,
/// whether the window stretches or crops the rows.
#[test]
fn tall_tab_is_one_button_beside_a_notch_and_without_one() {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ButtonCell, WireColor};
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::sized(crate::text::font::FontOptions::default().size);
        let (normal, compact) = (scene.normal.metrics(), scene.compact.metrics());
        let row = normal.height;
        let band = |height: u32, pitch: u32| Band {
            origin: (0, ((height - 2 * pitch) / 2) as i32),
            height,
            rows: 2,
            cell: row,
            pitch,
            crop: (row - pitch) / 2,
        };
        let text = scene.compact.text_span().height;
        let count = (2 * row / compact.height) as usize;
        let cols = (14 * normal.width / compact.width) as usize;
        let face = [100, 120, 140];
        let bar = Painter::state(count, cols, |painter| {
            for line in 0..count {
                painter.styled(line, 2, "    ", |cell| {
                    cell.bg = WireColor::Rgb(face[0], face[1], face[2]).pack();
                    cell.attrs |= ButtonCell {
                        joined: line > 0,
                        ..Default::default()
                    }
                    .attrs();
                });
            }
        });
        let tight = (count as u32 * (text + 1)).div_ceil(2).min(row);
        for band in [
            None,
            Some(band(2 * row + 6, row)),
            Some(band(2 * tight, tight)),
        ] {
            let (picture, _) = tab_bar_drawn(renderer, &mut scene, &bar, 2, band, false);
            let pixel = |x: u32, y: u32| {
                let [r, g, b, _] = baseline_offset_atlas_retry_pixel(&picture, x, y);
                [r, g, b]
            };
            let (light, dark) = ([177, 187, 197], [60, 72, 84]);
            let stroke = compact.stroke;
            let bottom = band.map_or(2 * row, |band| band.height);
            let (left, right) = (2 * compact.width, 6 * compact.width);
            for y in 0..bottom {
                let inner = if y < stroke {
                    light
                } else if y >= bottom - stroke {
                    dark
                } else {
                    face
                };
                assert_eq!(pixel((left + right) / 2, y), inner, "{band:?} at {y}");
                if y >= stroke && y < bottom - stroke {
                    assert_eq!(pixel(left, y), light, "{band:?} at {y}");
                    assert_eq!(pixel(right - 1, y), dark, "{band:?} at {y}");
                }
            }
        }
    });
}

/// The name of a layout beside the tabs has its colour in one row's height, and the bar's above and
/// below it.
#[test]
fn layout_name_beside_a_notch_does_not_fill_the_band() {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ButtonCell, WireColor};
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::sized(crate::text::font::FontOptions::default().size);
        let (normal, compact) = (scene.normal.metrics(), scene.compact.metrics());
        let cols = (14 * normal.width / compact.width) as usize;
        let (bar_colour, name) = ([10, 20, 30], [100, 120, 140]);
        let pack = |[r, g, b]: [u8; 3]| WireColor::Rgb(r, g, b).pack();
        // A host name under the pointer is beside the button in all rows, in more cells than the bar
        // has left. Its colour can be that of the layout's name.
        let highlights = [None, Some([180, 190, 200]), Some(name)];
        for (rows, highlight) in [2, 3]
            .into_iter()
            .flat_map(|rows| highlights.map(|h| (rows, h)))
        {
            let label = if highlight.is_some() { 9 } else { 0 };
            let count = (rows * normal.height / compact.height) as usize;
            let above = (count - 2) / 2;
            let bar = Painter::state(count, cols, |painter| {
                for row in 0..count {
                    painter.styled(row, 0, &" ".repeat(cols), |cell| cell.bg = pack(bar_colour));
                    painter.styled(row, label, "  ", |cell| {
                        cell.bg = pack([200, 0, 0]);
                        cell.attrs |= ButtonCell {
                            joined: row > 0,
                            ..Default::default()
                        }
                        .attrs();
                    });
                    if let Some(highlight) = highlight {
                        painter
                            .styled(row, 0, &" ".repeat(label), |cell| cell.bg = pack(highlight));
                    }
                }
                painter.styled(above, label + 3, "keys", |cell| cell.bg = pack(bar_colour));
                painter.styled(above + 1, label + 3, " ab ", |cell| cell.bg = pack(name));
            });
            let height = rows * normal.height + 6;
            let band = Band {
                origin: (0, 3),
                height,
                rows,
                cell: normal.height,
                pitch: normal.height,
                crop: 0,
            };
            let (picture, _) =
                tab_bar_drawn(renderer, &mut scene, &bar, rows as u16, Some(band), false);
            let x = (label as u32 + 3) * compact.width + 1;
            let shown: Vec<_> = (0..height)
                .map(|y| {
                    let [r, g, b, _] = baseline_offset_atlas_retry_pixel(&picture, x, y);
                    [r, g, b]
                })
                .collect();
            let filled = shown.iter().filter(|colour| **colour == name).count();
            let of = format!("{rows} rows, highlight {highlight:?}, {cols} columns");
            assert_eq!(filled, compact.height as usize, "{of}");
            assert_eq!(shown[0], bar_colour, "{of}");
            assert_eq!(shown[height as usize - 1], bar_colour, "{of}");
        }
    });
}

/// The pixel rows that have a colour in a picture, and how many pixels of it each has.
fn rows_of_colour(picture: &[u8], colour: impl Fn([u8; 3]) -> bool) -> Vec<(u32, usize)> {
    let width = 768;
    (0..384)
        .map(|y| {
            let row = (0..width).filter(|x| {
                let [r, g, b, _] = baseline_offset_atlas_retry_pixel(picture, *x, y);
                colour([r, g, b])
            });
            (y, row.count())
        })
        .filter(|(_, count)| *count > 0)
        .collect()
}

/// At every font size, a title is as far from the top of its button as from the bottom and has
/// every pixel it has on a row of its own, whether the window crops the rows or not.
#[test]
fn titles_beside_a_notch_are_in_the_middle_of_their_buttons() {
    use crate::render::scene::{
        band_rects, centred, has_buttons, placed_edges, row_places, BlinkPhase, ButtonEdges,
        CursorOptions, SceneInputs, Transparency,
    };
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ButtonCell, WireColor};
    const FACE: [u8; 3] = [0, 0, 120];
    const MARKER: [u8; 3] = [0, 250, 0];
    let painted = |rows: usize, line: usize| {
        Painter::state(rows, 14, |painter| {
            for row in 0..rows {
                let text = if row == line { " HEH  " } else { "      " };
                painter.styled(row, 1, text, |cell| {
                    cell.fg = WireColor::Rgb(250, 0, 0).pack();
                    cell.bg = WireColor::Rgb(FACE[0], FACE[1], FACE[2]).pack();
                    cell.attrs |= ButtonCell {
                        joined: row > 0,
                        ..Default::default()
                    }
                    .attrs();
                });
                // Another client's marker.
                if row == line {
                    painter.styled(row, 5, " ", |cell| {
                        cell.bg = WireColor::Rgb(MARKER[0], MARKER[1], MARKER[2]).pack();
                        cell.attrs |= ButtonCell {
                            joined: row > 0,
                            ..Default::default()
                        }
                        .attrs();
                    });
                }
            }
        })
    };
    with_renderer(|renderer| {
        for size in [9.0, 11.0, 13.0, 16.0, 19.0] {
            let mut scene = CompactPaneScene::sized(size);
            let metrics = scene.normal.metrics();
            let text = scene.normal.text_span();
            let paints = crate::emulation::color::Paints::default();
            let mut draw = |state: &crate::emulation::terminal::TerminalState,
                            band: Option<Band>| {
                let rows = state.size().rows;
                assert!((0..rows).all(|row| has_buttons(state, row)));
                // Without a band the letters stay where the font has them.
                let centre = band.is_some();
                let band = band.unwrap_or(Band {
                    origin: (0, 0),
                    height: rows as u32 * metrics.height,
                    rows: rows as u32,
                    cell: metrics.height,
                    pitch: metrics.height,
                    crop: 0,
                });
                let origin = (0, band.height as i32 - (band.rows * band.cell) as i32);
                let first = band.origin.1 - origin.1;
                let span = -origin.1..band.height as i32 - origin.1;
                let crop = (band.pitch, band.crop);
                let mut places = row_places(0..rows, first, crop, span.clone(), (0, 0));
                if centre {
                    places = centred(places, crop, band.cell);
                }
                let mut margins = band_rects(
                    state,
                    &paints,
                    metrics,
                    Transparency::default(),
                    0..rows,
                    first,
                    band.pitch,
                    span,
                    (0, 0),
                    true,
                );
                let edges = ButtonEdges::default();
                margins.extend(placed_edges(state, &paints, metrics, edges, &places));
                let mut retained = RetainedScene::new();
                retained.set_buttons(Some(edges), places);
                retained.refresh(
                    SceneInputs {
                        state,
                        phase: BlinkPhase::On,
                        paints: &paints,
                        cursor: CursorOptions::default(),
                        hovered_link: None,
                        preedit: None,
                    },
                    &mut scene.normal,
                );
                renderer.draw_retained(
                    &retained,
                    scene.normal.atlases(),
                    (768, 384),
                    Frame {
                        origin,
                        band: Some(band),
                        margins: &margins,
                        ..Default::default()
                    },
                );
                read_framebuffer(renderer)
            };
            // The light edge of this face has a red of 127.
            let ink = |picture: &[u8]| rows_of_colour(picture, |[r, _, _]| r > 140);
            let marker = |picture: &[u8]| rows_of_colour(picture, |pixel| pixel == MARKER);
            let counts =
                |rows: &[(u32, usize)]| rows.iter().map(|(_, count)| *count).collect::<Vec<_>>();
            let alone = draw(&painted(1, 0), None);
            let (letters, block) = (ink(&alone), marker(&alone));
            assert!(!letters.is_empty() && !block.is_empty());
            let tight = text.height + 1;
            for (rows, pitch, extra) in (1..=4)
                .flat_map(|rows| [metrics.height, tight].map(|pitch| (rows, pitch)))
                .flat_map(|(rows, pitch)| [0, 3, 6].map(move |extra| (rows, pitch, extra)))
            {
                let height = rows as u32 * pitch + extra;
                let above = (pitch - text.height) / 2;
                let band = Band {
                    origin: (0, (extra / 2) as i32),
                    height,
                    rows: rows as u32,
                    cell: metrics.height,
                    pitch,
                    crop: text.top.saturating_sub(above).min(metrics.height - pitch),
                };
                let picture = draw(&painted(rows, (rows - 1) / 2), Some(band));
                let shown = ink(&picture);
                let what = format!("{size} points, {band:?}");
                assert_eq!(counts(&shown), counts(&letters), "{what}");
                // The letters of a font need not fill the span measured for all of them.
                let inset_top = letters[0].0 as i32 - text.top as i32;
                let inset_bottom =
                    (text.top + text.height) as i32 - 1 - letters.last().unwrap().0 as i32;
                let top = shown[0].0 as i32 - inset_top;
                let bottom = height as i32 - 1 - shown.last().unwrap().0 as i32 - inset_bottom;
                assert!((top - bottom).abs() <= 1, "{what}: {top} and {bottom}");
                // The marker is still a solid block around the same letters.
                let block = marker(&picture);
                let (start, end) = (block[0].0, block.last().unwrap().0);
                assert_eq!(block.len() as u32, end - start + 1, "{what}");
                // The button's edges are drawn over it.
                let (upper, lower) = (metrics.stroke, height - 1 - metrics.stroke);
                assert!(start <= shown[0].0.max(upper), "{what}");
                assert!(end >= shown.last().unwrap().0.min(lower), "{what}");
                assert!(block.len() as u32 <= pitch, "{what}");
            }
        }
    });
}

/// The bar's own compact rows centre a title too.
#[test]
fn compact_titles_beside_a_notch_are_in_the_middle_of_their_buttons() {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ButtonCell, WireColor};
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::sized(crate::text::font::FontOptions::default().size);
        let (normal, compact) = (scene.normal.metrics(), scene.compact.metrics());
        let text = scene.compact.text_span();
        let cols = (14 * normal.width / compact.width) as usize;
        for count in 2..=4 {
            let bar = Painter::state(count, cols, |painter| {
                for row in 0..count {
                    let text = if row == (count - 1) / 2 {
                        " HEH "
                    } else {
                        "     "
                    };
                    painter.styled(row, 2, text, |cell| {
                        cell.fg = WireColor::Rgb(250, 0, 0).pack();
                        cell.bg = WireColor::Rgb(0, 0, 120).pack();
                        cell.attrs |= ButtonCell {
                            joined: row > 0,
                            ..Default::default()
                        }
                        .attrs();
                    });
                }
            });
            for pitch in [compact.height, text.height + 1] {
                let height = count as u32 * pitch;
                let band = Band {
                    origin: (0, 0),
                    height,
                    rows: 2,
                    cell: normal.height,
                    pitch: (height / 2).min(normal.height),
                    crop: 0,
                };
                let (picture, rows) =
                    tab_bar_drawn(renderer, &mut scene, &bar, 2, Some(band), false);
                assert_eq!(rows.parts[0].pitch, pitch);
                let shown = rows_of_colour(&picture, |[r, g, _]| r > 140 && g < 60);
                let (top, last) = (shown[0].0, shown.last().unwrap().0);
                let bottom = height - 1 - last;
                assert!(
                    top.abs_diff(bottom) <= 2,
                    "{count} rows: {top} and {bottom}"
                );
            }
        }
    });
}

#[test]
fn group_and_tab_arrows_are_centred_in_their_own_rows() {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::WireColor;
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::sized(crate::text::font::FontOptions::default().size);
        let (normal, compact) = (scene.normal.metrics(), scene.compact.metrics());
        let cols = (14 * normal.width / compact.width) as usize;
        let bar = Painter::state(2, cols, |p| {
            for row in 0..2 {
                p.styled(row, 2, "\u{e0b0}", |cell| {
                    cell.fg = WireColor::Rgb(250, 0, 0).pack();
                });
            }
        });
        let (picture, _) = tab_bar_drawn(renderer, &mut scene, &bar, 2, None, false);
        let ink = rows_of_colour(&picture, |[r, g, _]| r > g.saturating_add(60));
        for row in 0..2 {
            let top = row * normal.height;
            let bottom = top + normal.height;
            let mut arrow = ink.iter().filter(|(y, _)| (top..bottom).contains(y));
            let above = arrow.next().unwrap().0 - top;
            let below = bottom - 1 - arrow.next_back().unwrap().0;
            assert!(
                above.abs_diff(below) <= 1,
                "row {row}: {above} above, {below} below"
            );
        }
    });
}

/// The compact rows of a group and of the tabs below it are centred on their own, and what moves out
/// of them is not cut.
#[test]
fn compact_titles_of_single_rows_beside_a_notch_are_whole() {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ButtonCell, WireColor, ATTR_BOLD};
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::sized(crate::text::font::FontOptions::default().size);
        let (normal, compact) = (scene.normal.metrics(), scene.compact.metrics());
        let cols = (14 * normal.width / compact.width) as usize;
        for (row, title) in [0, 1]
            .into_iter()
            .flat_map(|row| ["\u{c9}", "\u{c7}"].map(|title| (row, title)))
        {
            let bar = Painter::state(2, cols, |painter| {
                painter.styled(row, 2, title, |cell| {
                    cell.fg = WireColor::Rgb(250, 0, 0).pack();
                    cell.attrs |= ATTR_BOLD | ButtonCell::default().attrs();
                });
            });
            let height = 2 * compact.height + 12;
            let band = Band {
                origin: (0, 0),
                height,
                rows: 2,
                cell: normal.height,
                pitch: (height / 2).min(normal.height),
                crop: 0,
            };
            let mut shown = |band| {
                let (picture, rows) = tab_bar_drawn(renderer, &mut scene, &bar, 2, band, false);
                assert_eq!(rows.parts[0].pitch, compact.height);
                let part = rows
                    .parts
                    .iter()
                    .find(|part| part.rows.contains(&row))
                    .unwrap();
                let first = part.first as u32 + (row - part.rows.start) as u32 * compact.height;
                // Also where the letters are over the edges of the button, which are grey.
                let ink = rows_of_colour(&picture, |[r, g, _]| r > g.saturating_add(60));
                let counts: Vec<_> = ink.iter().map(|(_, count)| *count).collect();
                (ink[0].0 as i32 - first as i32, counts)
            };
            let ((still, whole), (moved, beside)) = (shown(None), shown(Some(band)));
            assert_eq!(beside, whole, "{title} in row {row}");
            assert_eq!(moved < still, row == 0, "{title} in row {row}");
        }
    });
}

/// Buttons in a frame row of a notch band reach the band's top and bottom, and none of their edges
/// show in the rows below it.
#[test]
fn notch_band_button_edges_stay_in_the_band() {
    use crate::render::scene::{band_rects, placed_edges, row_places, ButtonEdges};
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs, Transparency};
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ButtonCell, WireColor};
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::sized(crate::text::font::FontOptions::default().size);
        let metrics = scene.normal.metrics();
        let paints = crate::emulation::color::Paints::default();
        let face = [100, 120, 140];
        let state = Painter::state(3, 8, |painter| {
            painter.styled(0, 2, "    ", |cell| {
                cell.bg = WireColor::Rgb(face[0], face[1], face[2]).pack();
                cell.attrs |= ButtonCell::default().attrs();
            });
        });
        let band = Band {
            origin: (0, 5),
            height: metrics.height + 10,
            rows: 1,
            cell: metrics.height,
            pitch: metrics.height,
            crop: 0,
        };
        let origin = (0, 10);
        let span = -origin.1..band.height as i32 - origin.1;
        let first = band.origin.1 - origin.1;
        let places = row_places(0..1, first, (band.pitch, 0), span.clone(), (0, 0));
        let mut margins = band_rects(
            &state,
            &paints,
            metrics,
            Transparency::default(),
            0..1,
            first,
            band.pitch,
            span,
            (0, 0),
            false,
        );
        let edges = ButtonEdges::default();
        margins.extend(placed_edges(&state, &paints, metrics, edges, &places));
        let mut retained = RetainedScene::new();
        retained.set_buttons(Some(edges), places);
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            &mut scene.normal,
        );
        renderer.draw_retained(
            &retained,
            scene.normal.atlases(),
            (768, 384),
            Frame {
                origin,
                band: Some(band),
                margins: &margins,
                ..Default::default()
            },
        );
        let picture = read_framebuffer(renderer);
        let pixel = |x: u32, y: u32| {
            let [r, g, b, _] = baseline_offset_atlas_retry_pixel(&picture, x, y);
            [r, g, b]
        };
        let (light, dark) = ([177, 187, 197], [60, 72, 84]);
        let (left, right) = (2 * metrics.width, 6 * metrics.width - 1);
        let below = pixel(0, band.height + 1);
        for y in 0..band.height + 2 * metrics.height {
            let expected = if y < metrics.stroke {
                [light, light]
            } else if y < band.height - metrics.stroke {
                [face, dark]
            } else if y < band.height {
                [dark, dark]
            } else {
                [below, below]
            };
            let middle = pixel((left + right) / 2, y);
            assert_eq!(middle, expected[0], "middle at {y}");
            if y >= metrics.stroke {
                assert_eq!(pixel(right, y), expected[1], "right at {y}");
            }
        }
    });
}

/// Draws a scene of one row's buttons in a notch band and gives the picture. The band's rows are
/// centred if their `text` is.
fn band_drawn(
    renderer: &mut Renderer,
    cache: &mut crate::render::atlas::GlyphCache,
    state: &crate::emulation::terminal::TerminalState,
    band: Band,
    text: bool,
) -> Vec<u8> {
    use crate::render::scene::{centred, row_places, BlinkPhase, CursorOptions, SceneInputs};
    let origin = (0, band.height as i32 - (band.rows * band.cell) as i32);
    let crop = (band.pitch, band.crop);
    let span = -origin.1..band.height as i32 - origin.1;
    let first = band.origin.1 - origin.1;
    let mut places = row_places(0..band.rows as usize, first, crop, span, (0, 0));
    if text {
        places = centred(places, crop, band.cell);
    }
    let mut retained = RetainedScene::new();
    retained.set_buttons(None, places);
    retained.refresh(
        SceneInputs {
            state,
            phase: BlinkPhase::On,
            paints: &crate::emulation::color::Paints::default(),
            cursor: CursorOptions::default(),
            hovered_link: None,
            preedit: None,
        },
        cache,
    );
    renderer.draw_retained(
        &retained,
        cache.atlases(),
        (768, 384),
        Frame {
            origin,
            band: Some(band),
            ..Default::default()
        },
    );
    read_framebuffer(renderer)
}

/// A character as high as its cell reaches out of the row once its title moves. It is still whole
/// there, and does not show at the top of the grid too.
#[test]
fn a_title_moved_beside_a_notch_does_not_show_below_the_band() {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ButtonCell, WireColor};
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::sized(crate::text::font::FontOptions::default().size);
        let cell = scene.normal.metrics().height;
        let state = Painter::state(3, 8, |painter| {
            painter.styled(0, 2, " \u{2588} ", |cell| {
                cell.fg = WireColor::Rgb(250, 0, 0).pack();
                cell.bg = WireColor::Rgb(0, 0, 120).pack();
                cell.attrs |= ButtonCell::default().attrs();
            });
        });
        // All the space left over is below the row.
        let band = Band {
            origin: (0, 0),
            height: cell + 12,
            rows: 1,
            cell,
            pitch: cell,
            crop: 0,
        };
        let picture = band_drawn(renderer, &mut scene.normal, &state, band, true);
        let shown = rows_of_colour(&picture, |[r, _, _]| r > 140);
        assert!(shown[0].0 > 0, "the title did not move");
        assert_eq!(shown.len() as u32, cell);
    });
}

/// The groups are in the first row of a band and the tabs in the second one, so each row centres its
/// own titles, with the pixels left over beside it.
#[test]
fn titles_of_single_rows_beside_a_notch_are_whole_and_in_the_middle() {
    use crate::testing::painter::Painter;
    use yinz_types::structured_render::{ButtonCell, WireColor, ATTR_BOLD};
    with_renderer(|renderer| {
        for size in [9.0, 11.0, 13.0, 16.0, 19.0] {
            let mut scene = CompactPaneScene::sized(size);
            let cell = scene.normal.metrics().height;
            for (row, extra) in [0, 1]
                .into_iter()
                .flat_map(|row| [10, 30].map(|extra| (row, extra)))
            {
                let first = extra / 2;
                let band = Band {
                    origin: (0, first as i32),
                    height: 2 * cell + extra,
                    rows: 2,
                    cell,
                    pitch: cell,
                    crop: 0,
                };
                // The pixels above and below the title in its strip. Accents can reach out of it.
                let between = first + cell;
                let strip = [0..between, between..band.height][row].clone();
                let around = |shown: &[(u32, usize)]| {
                    let end = shown.last().unwrap().0 as i32 + 1;
                    [
                        shown[0].0 as i32 - strip.start as i32,
                        strip.end as i32 - end,
                    ]
                };
                let text = scene.normal.text_span();
                let cell_top = first + row as u32 * cell - strip.start;
                let letters = [
                    cell_top + text.top,
                    strip.end - strip.start - cell_top - text.top - text.height,
                ]
                .map(|pixels| pixels as i32);
                for title in ["\u{c9}", "\u{dc}", "\u{c5}", "\u{c7}", "gj"] {
                    let state = Painter::state(4, 8, |painter| {
                        painter.styled(row, 1, title, |cell| {
                            cell.fg = WireColor::Rgb(250, 0, 0).pack();
                            cell.attrs |= ATTR_BOLD | ButtonCell::default().attrs();
                        });
                    });
                    let mut shown = |centred| {
                        let normal = &mut scene.normal;
                        let picture = band_drawn(renderer, normal, &state, band, centred);
                        rows_of_colour(&picture, |[r, _, _]| r > 60)
                    };
                    let (still, moved) = (shown(false), shown(true));
                    let what = format!("{title} at {size} points in row {row} of {band:?}");
                    let counts = |rows: &[(u32, usize)]| -> Vec<_> {
                        rows.iter().map(|(_, count)| *count).collect()
                    };
                    assert_eq!(counts(&moved), counts(&still), "{what}");
                    let [above, below] = around(&moved);
                    let [inset_top, inset_bottom] = around(&still);
                    let above = above - inset_top + letters[0];
                    let below = below - inset_bottom + letters[1];
                    assert!((above - below).abs() <= 1, "{what}: {above} and {below}");
                }
            }
        }
    });
}

/// Letters can be higher than their cells. At the edge of a band without a gap they reach into the
/// next row as in any grid.
#[test]
fn letters_reach_over_the_edge_of_a_band_that_its_rows_fill() {
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
    use crate::testing::painter::Painter;
    let mut options = crate::text::font::FontOptions::default();
    options.cell.line_height = 0.7;
    with_renderer(|renderer| {
        let mut cache = fixture_cache(&options);
        let cell = cache.metrics().height;
        let band = Band {
            origin: (0, 0),
            height: 2 * cell,
            rows: 2,
            cell,
            pitch: cell,
            crop: 0,
        };
        for (row, text) in [(1, "gj\u{c7}|"), (2, "\u{c9}\u{dc}|")] {
            let state = Painter::state(4, 8, |painter| painter.text(row, 1, text));
            let beside = band_drawn(renderer, &mut cache, &state, band, true);
            let mut retained = RetainedScene::new();
            retained.refresh(
                SceneInputs {
                    state: &state,
                    phase: BlinkPhase::On,
                    paints: &crate::emulation::color::Paints::default(),
                    cursor: CursorOptions::default(),
                    hovered_link: None,
                    preedit: None,
                },
                &mut cache,
            );
            renderer.draw_retained(&retained, cache.atlases(), (768, 384), Frame::default());
            let plain = read_framebuffer(renderer);
            let ink = |picture: &[u8]| rows_of_colour(picture, |[r, _, _]| r > 60);
            let whole = ink(&plain);
            let rows = whole[0].0..whole.last().unwrap().0;
            assert!(rows.contains(&band.height), "{text} stays in its row");
            assert_eq!(ink(&beside), whole, "{text}");
        }
    });
}

/// A label in a proportional font and deep edges look the same in a notch band as in other rows.
#[test]
fn proportional_labels_and_deep_edges_are_drawn_in_and_below_a_notch_band() {
    use crate::render::scene::{
        placed_edges, row_places, BlinkPhase, ButtonEdges, CursorOptions, SceneInputs,
    };
    use crate::testing::painter::Painter;
    use crate::text::font::labels_tests::{proportional, stack};
    use yinz_types::input::native_terminal::{ButtonDepth, TerminalConfig};
    use yinz_types::structured_render::{ButtonCell, WireColor};
    with_renderer(|renderer| {
        let mut cache = crate::render::atlas::GlyphCache::new(stack(Some(proportional()), None));
        let metrics = cache.metrics();
        let paints = crate::emulation::color::Paints::default();
        let (face, ink) = ([100, 120, 140], [255, 255, 255]);
        let state = Painter::state(3, 16, |painter| {
            for row in [0, 2] {
                painter.styled(row, 1, "  illicit  ", |cell| {
                    cell.bg = WireColor::Rgb(face[0], face[1], face[2]).pack();
                    cell.fg = WireColor::Rgb(ink[0], ink[1], ink[2]).pack();
                    cell.attrs |= ButtonCell::default().attrs();
                });
            }
            painter.hidden_cursor(1, 0);
        });
        // The band has the first row, one pixel lower than its cell would be.
        let band = Band {
            origin: (0, 1),
            height: metrics.height + 1,
            rows: 1,
            cell: metrics.height,
            pitch: metrics.height,
            crop: 0,
        };
        let origin = (0, 1);
        let span = 0..metrics.height as i32;
        let places = row_places(0..1, 0, (band.pitch, 0), span, (0, 0));
        let settings = TerminalConfig {
            button_depth: Some(ButtonDepth::Pixels(3)),
            ..TerminalConfig::default()
        };
        let edges = ButtonEdges::new(&settings, 1.0).unwrap();
        let margins = placed_edges(&state, &paints, metrics, edges, &places);
        let mut retained = RetainedScene::new();
        retained.set_buttons(Some(edges), places);
        retained.refresh(
            SceneInputs {
                state: &state,
                phase: BlinkPhase::On,
                paints: &paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            },
            &mut cache,
        );
        renderer.draw_retained(
            &retained,
            cache.atlases(),
            (768, 384),
            Frame {
                origin,
                band: Some(band),
                margins: &margins,
                ..Default::default()
            },
        );
        let picture = read_framebuffer(renderer);
        let pixel = |x: u32, y: u32| {
            let at = ((384 - 1 - y) * 768 + x) as usize * 4;
            [picture[at], picture[at + 1], picture[at + 2]]
        };
        let (light, dark) = ([177, 187, 197], [60, 72, 84]);
        let (left, right) = (metrics.width, 12 * metrics.width - 1);
        for top in [1, 1 + 2 * metrics.height] {
            let (middle, bottom) = (top + metrics.height / 2, top + metrics.height - 1);
            for inset in 0..3 {
                assert_eq!(pixel(left + 6, top + inset), light, "{top} {inset}");
                assert_eq!(pixel(left + 6, bottom - inset), dark, "{top} {inset}");
                assert_eq!(pixel(left + inset, middle), light, "{top} {inset}");
                assert_eq!(pixel(right - inset, middle), dark, "{top} {inset}");
            }
            assert_eq!(pixel(left + 3, middle), face, "{top}");
            // The letters are bright, and together narrower than their seven cells.
            let bright = |x: u32| (top + 3..bottom - 2).any(|y| pixel(x, y)[0] > 200);
            let lit: Vec<u32> = (left + 3..right - 2).filter(|x| bright(*x)).collect();
            let (first, last) = (lit[0], lit[lit.len() - 1]);
            assert!(last - first < 6 * metrics.width, "{top}: {first} {last}");
            assert!(first > 3 * metrics.width && last < 10 * metrics.width);
        }
    });
}

/// Bands that hold the bar's rows whole, tightly, and only in part, and no band at all.
#[test]
fn tab_bar_rows_are_drawn_whole_in_and_beside_a_notch_band() {
    use crate::emulation::color::Paints;
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
    use yinz_types::structured_render::WireColor;
    // The second size is that of a band with one row.
    let sizes = [
        crate::text::font::FontOptions::default().size,
        29.0 * 96.0 / 72.0,
    ];
    for size in sizes {
        with_renderer(|renderer| {
            let mut scene = CompactPaneScene::sized(size);
            let (normal, compact) = (scene.normal.metrics(), scene.compact.metrics());
            let text = scene.compact.text_span();
            let cell = normal.height;
            let band = |height: u32, rows: u32, pitch: u32| Band {
                origin: (0, ((height - rows * pitch) / 2) as i32),
                height,
                rows,
                cell,
                pitch,
                crop: (cell - pitch) / 2,
            };
            let cols = (14 * normal.width / compact.width) as usize;
            for (height, band) in [
                (1, None),
                (2, None),
                (2, Some(band(2 * cell + 5, 2, cell))),
                (2, Some(band(2 * text.height + 2, 2, text.height + 1))),
                (2, Some(band(cell + 9, 1, cell))),
            ] {
                let count = (u32::from(height) * cell / compact.height) as usize;
                let bar = crate::testing::painter::Painter::state(count, cols, |p| {
                    for row in 0..count {
                        for col in 0..cols {
                            // The first column shows only the row's colour.
                            let text = if col == 0 {
                                " "
                            } else {
                                ["g", "T", "8"][(row + col) % 3]
                            };
                            p.styled(row, col, text, |cell| {
                                cell.bg = WireColor::Rgb(0, 40 * (row as u8 + 1), 9).pack();
                            });
                        }
                    }
                });
                // The same cells as a frame of their own.
                let mut plain = RetainedScene::new();
                plain.refresh(
                    SceneInputs {
                        state: &bar,
                        phase: BlinkPhase::On,
                        paints: &Paints::default(),
                        cursor: CursorOptions::default(),
                        hovered_link: None,
                        preedit: None,
                    },
                    &mut scene.compact,
                );
                renderer.draw_retained(
                    &plain,
                    scene.compact.atlases(),
                    (768, 384),
                    Frame::default(),
                );
                let plain = read_framebuffer(renderer);
                let (drawn, rows) = tab_bar_drawn(renderer, &mut scene, &bar, height, band, false);
                let pixel = baseline_offset_atlas_retry_pixel;
                let mut shown = 0;
                for part in &rows.parts {
                    assert!(part.crop <= text.top, "{height} {band:?}");
                    assert!(
                        part.crop + part.pitch >= text.top + text.height,
                        "{height} {band:?}: letters are cut"
                    );
                    for (slot, row) in part.rows.clone().enumerate() {
                        shown += 1;
                        let top = part.first as u32 + slot as u32 * part.pitch;
                        for y in 0..part.pitch {
                            for x in 0..cols as u32 * compact.width {
                                assert_eq!(
                                    pixel(&drawn, x, top + y),
                                    pixel(&plain, x, row as u32 * compact.height + part.crop + y),
                                    "{height} {band:?} row {row} at {x}, {y}"
                                );
                            }
                        }
                    }
                }
                assert_eq!(shown, count);
                // Between and around the rows are the colours of the nearest one.
                for part in &rows.parts {
                    for y in part.regions[0].top..part.regions[0].bottom {
                        let slot = (y - part.first).div_euclid(part.pitch as i32);
                        let row =
                            part.rows.start + slot.clamp(0, part.rows.len() as i32 - 1) as usize;
                        let expected = [0, 40 * (row as u8 + 1), 9, 255];
                        assert_eq!(
                            pixel(&drawn, 0, y as u32),
                            expected,
                            "{height} {band:?} {y}"
                        );
                    }
                }
                // The colours reach the bar's edges, and the frame goes on below.
                let bottom = match band {
                    Some(band) => band.height + (u32::from(height) - band.rows) * cell,
                    None => u32::from(height) * cell,
                };
                let last = [0, 40 * count as u8, 9, 255];
                assert_eq!(pixel(&drawn, 0, 0), [0, 40, 9, 255], "{height} {band:?}");
                assert_eq!(pixel(&drawn, 0, bottom - 1), last, "{height} {band:?}");
                assert_ne!(pixel(&drawn, 0, bottom), last, "{height} {band:?}");
            }
        });
    }
}

#[test]
fn tab_bar_stays_below_a_popup_and_keeps_a_see_through_background() {
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::new();
        let (normal, compact) = (scene.normal.metrics(), scene.compact.metrics());
        let cols = (14 * normal.width / compact.width) as usize;
        let pixel = baseline_offset_atlas_retry_pixel;
        let green = compact_pane_filled((cols, 1), |_, _| [0, 200, 0]);
        let (plain, _) = tab_bar_drawn(renderer, &mut scene, &green, 1, None, false);
        let (covered, _) = tab_bar_drawn(renderer, &mut scene, &green, 1, None, true);
        let popup = 3 * normal.width..5 * normal.width;
        for y in 0..normal.height {
            for x in 0..14 * normal.width {
                assert_eq!(pixel(&plain, x, y), [0, 200, 0, 255], "{x}, {y}");
                if !popup.contains(&x) {
                    assert_eq!(pixel(&covered, x, y), [0, 200, 0, 255], "{x}, {y}");
                }
            }
        }
        assert!(popup
            .clone()
            .all(|x| pixel(&covered, x, 0) != [0, 200, 0, 255]));

        scene.transparency = crate::render::scene::Transparency {
            opacity: 0.5,
            mode: yinz_types::input::native_terminal::OpacityMode::Background,
        };
        let blank = crate::testing::painter::Painter::state(1, cols, |_| {});
        let (blank, _) = tab_bar_drawn(renderer, &mut scene, &blank, 1, None, false);
        let clear = pixel(&blank, 700, 300);
        assert_ne!(clear[3], 255);
        for y in 0..normal.height {
            for x in 0..14 * normal.width {
                assert_eq!(pixel(&blank, x, y), clear, "{x}, {y}");
            }
        }
    });
}

/// Two panes at different text sizes in one pass each show their own glyphs, and one of them
/// still does after the other's size is gone.
#[test]
fn pane_text_sizes_in_one_pass_keep_their_own_glyphs() {
    use crate::emulation::color::Paints;
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs};
    use crate::text::font::FontOptions;
    with_renderer(|renderer| {
        let options = FontOptions::default();
        let mut base_glyphs = fixture_cache(&options);
        let base = crate::testing::painter::Painter::state(6, 14, |_| {});
        let paints = Paints::default();
        fn inputs<'a>(
            state: &'a crate::emulation::terminal::TerminalState,
            paints: &'a Paints,
        ) -> SceneInputs<'a> {
            SceneInputs {
                state,
                phase: BlinkPhase::On,
                paints,
                cursor: CursorOptions::default(),
                hovered_link: None,
                preedit: None,
            }
        }
        let mut retained = RetainedScene::new();
        retained.refresh(inputs(&base, &paints), &mut base_glyphs);
        // The letters differ, so that glyphs from the other pane's atlas would show.
        let mut panes = [(0.5, "Wg@"), (3.0, "M#")].map(|(factor, text)| {
            let mut glyphs = fixture_cache(&FontOptions {
                size: options.size * factor,
                ..options.clone()
            });
            let state = crate::testing::painter::Painter::state(1, 3, |p| {
                p.text(0, 0, text);
            });
            let mut scene = RetainedScene::new();
            scene.refresh(inputs(&state, &paints), &mut glyphs);
            (glyphs, scene)
        });
        let mut draw = |shown: &[usize]| {
            let mut pass = PanePass {
                atlases: vec![],
                layers: vec![],
            };
            let mut rest = panes.iter_mut().enumerate();
            for &index in shown {
                let (_, (glyphs, scene)) = rest.find(|(at, _)| *at == index).unwrap();
                let left = index as i32 * 200;
                pass.layers.push(PaneLayer {
                    atlas: pass.atlases.len(),
                    rows: scene.rows(),
                    fill: vec![],
                    origin: (left, 0),
                    lines: vec![],
                    regions: vec![PixelRect {
                        left,
                        top: 0,
                        right: left + 200,
                        bottom: 100,
                    }],
                    bar: None,
                });
                pass.atlases.push(glyphs.atlases());
            }
            renderer.draw_retained(
                &retained,
                base_glyphs.atlases(),
                (768, 384),
                Frame {
                    panes: Some(&pass),
                    ..Default::default()
                },
            );
            read_framebuffer(renderer)
        };
        let both = draw(&[0, 1]);
        for (index, other) in [(0, 1), (1, 0)] {
            let alone = draw(&[index]);
            let changes = compact_pane_changes(&both, &alone);
            assert!(!changes.is_empty());
            // All of the difference is where the other pane was.
            assert!(changes.iter().all(|(x, _)| *x as usize / 200 == other));
        }
        assert_eq!(compact_pane_changes(&both, &draw(&[0, 1])), []);
    });
}

/// A pane title with a colour of its own keeps its lines, from the top of its row to the bottom.
#[test]
fn title_lines_are_drawn_over_the_titles_background() {
    with_renderer(|renderer| {
        let mut scene = CompactPaneScene::new();
        let (normal, compact) = (scene.normal.metrics(), scene.compact.metrics());
        let cols = (14 * normal.width / compact.width) as usize;
        let green = compact_pane_filled((cols, 1), |_, _| [0, 200, 0]);
        let line = crate::render::scene::Rect {
            x: 9,
            y: 0,
            width: 1,
            height: normal.height,
            color: [250, 0, 0],
        };
        let (drawn, _) = title_drawn(renderer, &mut scene, &green, 1, None, false, vec![line]);
        for y in 0..normal.height {
            let pixel = |x| baseline_offset_atlas_retry_pixel(&drawn, x, y);
            assert_eq!(pixel(8), [0, 200, 0, 255], "{y}");
            assert_eq!(pixel(9), [250, 0, 0, 255], "{y}");
            assert_eq!(pixel(10), [0, 200, 0, 255], "{y}");
        }
    });
}

#[test]
fn tab_preview_preserves_indicator_and_media_without_pinning_the_image() {
    with_renderer(|renderer| {
        let size = (2, 1);
        assert!(renderer.begin_tab("b", size));
        let b = scene(i32::MIN, [255, 0, 0, 255]);
        let image = std::rc::Rc::downgrade(&b.images[0].image);
        let expected = pixels(renderer, &b);
        drop(b);
        assert!(image.upgrade().is_none());
        assert!(renderer.begin_tab("a", size));
        let mut a = scene(i32::MIN, [0, 0, 255, 255]);
        a.images[0].revision += 1;
        a.rects[0].color = [255, 255, 0];
        let live = pixels(renderer, &a);
        // The bar pixel covers the deep image. The content pixel exposes it.
        assert_eq!(expected, [0, 255, 0, 255, 255, 0, 0, 255]);
        assert_eq!(live, [255, 255, 0, 255, 0, 0, 255, 255]);
        let mask = [crate::render::scene::Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
            color: [0, 0, 255],
        }];
        for (id, indicator, wanted) in [
            ("b", &mask[..], vec![0, 0, 255, 255, 255, 0, 0, 255]),
            ("b", &[], expected),
            ("a", &[], live),
        ] {
            renderer.show_tab(id, indicator);
            assert_eq!(renderer.gl.read_pixels((2, 1)), wanted);
        }
        renderer.retain_tabs(&["a".into()], size);
        assert_eq!(renderer.tabs.len(), 1);
        renderer.retain_tabs(&[], size);
        assert!(renderer.tabs.is_empty());
        assert_eq!(renderer.gl.error(), glow::NO_ERROR);
    });
}

pub(crate) fn check_status_pixels(size: (u32, u32), indicator: &[crate::render::scene::Rect]) {
    with_renderer(|renderer| {
        assert!(renderer.begin_tab("c", size));
        renderer.gl.clear_color(1.0, 0.0, 1.0, 1.0);
        renderer.gl.clear(glow::COLOR_BUFFER_BIT);
        renderer.show_tab("c", indicator);
        let row = renderer.gl.read_pixels((size.0, 1));
        let (pixels, _) = row.as_chunks::<4>();
        assert!(pixels.iter().all(|pixel| *pixel == [255, 0, 255, 255]));
    });
}

#[test]
#[expect(
    unsafe_code,
    reason = "the test breaks uploads, which `Gl` does not offer"
)]
fn background_upload_failure_drops_the_texture_and_allows_retry() {
    with_renderer(|renderer| {
        let image = crate::render::image_io::Image {
            width: 2,
            height: 2,
            pixels: vec![255; 16],
        };
        renderer.set_background(Some(&image)).unwrap();
        // With an empty unpack buffer bound, no offset can supply the required pixels.
        // SAFETY: the context is current, and the call takes nothing.
        let buffer = unsafe { renderer.gl.raw().create_buffer().unwrap() };
        // SAFETY: the context is current. Until the buffer is deleted, GL takes the address of an
        // upload as an offset into it, finds no pixels there and only reports an error.
        unsafe {
            renderer
                .gl
                .raw()
                .bind_buffer(glow::PIXEL_UNPACK_BUFFER, Some(buffer))
        };
        let error = renderer.set_background(Some(&image)).unwrap_err();
        assert!(error.to_string().contains("GL error"), "{error}");
        assert!(renderer.background.is_none());
        // SAFETY: the context is current. Deleting the buffer also unbinds it.
        unsafe { renderer.gl.raw().delete_buffer(buffer) };
        // An unrelated earlier error must not poison the retry.
        renderer.gl.enable(glow::TEXTURE_2D);
        renderer.set_background(Some(&image)).unwrap();
        assert!(renderer.background.is_some());
        assert_eq!(renderer.gl.error(), glow::NO_ERROR);
    });
}

#[test]
fn background_image_fills_in_for_the_desktop_in_both_opacity_modes() {
    use crate::emulation::color::Paints;
    use crate::render::image_io::Image;
    use crate::render::scene::{BlinkPhase, CursorOptions, SceneInputs, Transparency};
    use crate::testing::painter::Painter;
    use yinz_types::input::native_terminal::{OpacityMode, TerminalConfig};
    use yinz_types::structured_render::WireColor;

    with_renderer(|renderer| {
        let options = crate::window::effective_font_options(
            &TerminalConfig {
                system_fonts: Some(false),
                ..TerminalConfig::default()
            },
            1.0,
            1.0,
        );
        let mut cache = fixture_cache(&options);
        let metrics = cache.metrics();
        let state = Painter::state(2, 8, |p| {
            p.styled(0, 0, " ", |cell| {
                cell.bg = WireColor::Rgb(200, 0, 0).pack();
            });
        });
        let paints = Paints {
            background: [40, 40, 40],
            ..Paints::default()
        };
        let target = (768, 384);
        let mut retained = RetainedScene::new();
        let mut draw_at = |renderer: &mut Renderer, opacity, mode, background, target| {
            retained.set_transparency(Transparency { opacity, mode });
            retained.refresh(
                SceneInputs {
                    state: &state,
                    phase: BlinkPhase::Off,
                    paints: &paints,
                    cursor: CursorOptions::default(),
                    hovered_link: None,
                    preedit: None,
                },
                &mut cache,
            );
            renderer.draw_retained(
                &retained,
                cache.atlases(),
                target,
                Frame {
                    background,
                    ..Frame::default()
                },
            );
            read_framebuffer(renderer)
        };
        let px = |pixels: &[u8], x, y| baseline_offset_atlas_retry_pixel(pixels, x, y);
        let near = |actual: [u8; 4], expected: [u8; 3], what: &str| {
            for channel in 0..3 {
                assert!(
                    actual[channel].abs_diff(expected[channel]) <= 1,
                    "{what}: {actual:?} instead of {expected:?}"
                );
            }
            // Nothing is left for a desktop to show through.
            assert!(actual[3] >= 254, "{what}: {actual:?}");
        };
        // The target is twice as wide as high, so it shows the middle half of a square image:
        // green over blue, without the red rows at its top and bottom.
        let (red, green, blue) = ([200, 0, 0, 255], [0, 200, 0, 255], [0, 0, 200, 255]);
        let rows = [red, green, blue, red].into_iter();
        let image = Image {
            width: 64,
            height: 64,
            pixels: rows.flat_map(|color| [color; 16 * 64].concat()).collect(),
        };
        let (background, everything) = (OpacityMode::Background, OpacityMode::Everything);
        let (upper, lower) = ((700, 60), (700, 330));
        let cell = (metrics.width / 2, metrics.height / 2);

        let mut draw = |renderer: &mut Renderer, opacity, mode, background| {
            draw_at(renderer, opacity, mode, background, target)
        };
        let plain = draw(renderer, 0.25, background, false);
        // Without an image yet, a frame that asks for one is an ordinary frame.
        assert_eq!(draw(renderer, 0.25, background, true), plain);

        renderer.set_background(Some(&image)).unwrap();
        assert_eq!(draw(renderer, 0.25, background, false), plain);
        for (mode, over_red) in [(background, [200, 0, 0]), (everything, [50, 150, 0])] {
            let drawn = draw(renderer, 0.25, mode, true);
            near(px(&drawn, upper.0, upper.1), [10, 160, 10], "upper half");
            near(px(&drawn, lower.0, lower.1), [10, 10, 160], "lower half");
            near(px(&drawn, cell.0, cell.1), over_red, "colored cell");
        }

        // An opaque window hides it.
        for mode in [background, everything] {
            let opaque = draw(renderer, 1.0, mode, true);
            near(px(&opaque, upper.0, upper.1), [40, 40, 40], "opaque");
        }

        renderer.set_background(None).unwrap();
        assert_eq!(draw(renderer, 0.25, background, true), plain);

        // The center samples opaque red and transparent green equally.
        use crate::render::image_io::{decode_picture, encode};
        let png = encode(&Image {
            width: 2,
            height: 2,
            pixels: [255, 0, 0, 255, 0, 255, 0, 0].repeat(2),
        })
        .unwrap();
        let edge = decode_picture(std::io::Cursor::new(png), 2).unwrap();
        renderer.set_background(Some(&edge)).unwrap();
        for mode in [background, everything] {
            let drawn = draw_at(renderer, 0.0, mode, true, (383, 383));
            // Readback uses the full 384-row framebuffer, with y measured from the top.
            let center = px(&drawn, 191, 192);
            for (channel, expected) in center.into_iter().zip([128, 0, 0, 128]) {
                assert!(channel.abs_diff(expected) <= 1, "{mode:?}: {center:?}");
            }
        }
    });
}

#[test]
fn an_image_with_too_few_pixels_never_reaches_the_driver() {
    with_renderer(|renderer| {
        let short = crate::render::image_io::Image {
            width: 2,
            height: 2,
            pixels: vec![255; 15],
        };
        let error = renderer.set_background(Some(&short)).unwrap_err();
        assert!(error.to_string().contains("needs 16"), "{error}");
        assert!(renderer.background.is_none());
        let gl = &renderer.gl;
        assert!(gl.texture_rows(PixelFormat::Red, 4, 1..3, &[0; 7]).is_err());
        assert!(gl
            .texture_image(PixelFormat::Rgba, (u32::MAX, u32::MAX), Some(&[]))
            .is_err());
        assert_eq!(gl.error(), glow::NO_ERROR);
    });
}

#[test]
#[should_panic(expected = "drew 3 vertices from 1 of 3")]
fn a_draw_cannot_read_past_its_vertices() {
    with_renderer(|renderer| {
        let bound = renderer.gl.bind_vertices(&renderer.solid.vertices);
        bound.write(&[0.0; 3 * SOLID_STRIDE as usize / 4]);
        bound.draw(0, 3);
        assert_eq!(renderer.gl.error(), glow::NO_ERROR);
        bound.draw(1, 3);
    });
}

#[test]
#[should_panic(expected = "vertices beyond the buffer: 2 at 4 of 5")]
fn an_update_cannot_write_past_its_vertices() {
    with_renderer(|renderer| {
        let bound = renderer.gl.bind_vertices(&renderer.solid.vertices);
        bound.write(&[0.0; 5]);
        bound.update(4, &[0.0; 2]);
    });
}

#[test]
#[should_panic(expected = "another vertex buffer was bound")]
fn vertices_cannot_be_used_after_others_are_bound() {
    with_renderer(|renderer| {
        let solid = renderer.gl.bind_vertices(&renderer.solid.vertices);
        renderer.gl.bind_vertices(&renderer.glyph.vertices);
        solid.write(&[0.0; 5]);
    });
}
