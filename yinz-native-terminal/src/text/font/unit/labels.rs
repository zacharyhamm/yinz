use super::*;
use crate::text::discovery::Discovery;
use crate::text::font::DEFAULT_FONT_SIZE;

/// Inter Regular and Bold: a proportional family with printable ASCII and an ellipsis.
pub(crate) const PROPORTIONAL: &str = "Inter";

/// The embedded terminal font, with these fonts for buttons and titles.
pub(crate) fn stack(buttons: Option<LabelFont>, titles: Option<LabelFont>) -> FontStack {
    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/test-fonts");
    let discovery = Discovery::synthetic(&fonts)
        .expect("label font tests need fixture discovery/libfontconfig");
    let options = FontOptions {
        buttons,
        titles,
        ..FontOptions::default()
    };
    FontStack::build_with(&options, Some(discovery)).unwrap()
}

pub(crate) fn proportional() -> LabelFont {
    LabelFont {
        family: Some(PROPORTIONAL.to_owned()),
        ..LabelFont::default()
    }
}

fn button(fonts: &FontStack, style: FaceStyle) -> LabelFace {
    fonts.label_face(LabelKind::Button, style).unwrap()
}

#[test]
fn labels_have_a_font_only_if_one_is_set() {
    let fonts = stack(None, Some(proportional()));
    assert_eq!(
        fonts.label_face(LabelKind::Button, FaceStyle::Regular),
        None
    );
    assert!(fonts
        .label_face(LabelKind::Title, FaceStyle::Regular)
        .is_some());
    let plain = stack(None, None);
    assert_eq!(plain.label_face(LabelKind::Title, FaceStyle::Bold), None);
    assert_eq!(fonts.metrics(), plain.metrics());
}

#[test]
fn a_label_family_follows_the_labels_style_unless_told_otherwise() {
    let fonts = stack(Some(proportional()), None);
    let (regular, bold) = (
        button(&fonts, FaceStyle::Regular).font,
        button(&fonts, FaceStyle::Bold).font,
    );
    assert_ne!(regular, bold);
    assert!(!fonts.primary.contains(&regular) && !fonts.primary.contains(&bold));

    let heavy = LabelFont {
        weight: Some(700),
        ..proportional()
    };
    let fonts = stack(Some(heavy), None);
    assert_eq!(
        button(&fonts, FaceStyle::Regular).font,
        button(&fonts, FaceStyle::Bold).font
    );
}

#[test]
fn a_label_without_a_usable_family_has_the_terminals_faces() {
    for family in [None, Some("No Such Family".to_owned())] {
        let fonts = stack(
            Some(LabelFont {
                family: family.clone(),
                ..LabelFont::default()
            }),
            None,
        );
        for style in FaceStyle::ALL {
            assert_eq!(
                button(&fonts, style).font,
                fonts.primary[style.index()],
                "{family:?}"
            );
        }
        let fonts = stack(
            Some(LabelFont {
                family,
                weight: Some(800),
                italic: Some(true),
                scale: None,
            }),
            None,
        );
        for style in FaceStyle::ALL {
            assert_eq!(
                button(&fonts, style).font,
                fonts.primary[FaceStyle::BoldItalic.index()]
            );
        }
    }
}

#[test]
fn a_label_can_be_lighter_than_an_embedded_terminal_font() {
    let options = FontOptions {
        weight: 800,
        buttons: Some(LabelFont {
            weight: Some(300),
            ..LabelFont::default()
        }),
        ..FontOptions::default()
    };
    let fonts = FontStack::build_with(&options, None).unwrap();
    assert_eq!(button(&fonts, FaceStyle::Bold).font, FontId(0));
    assert_ne!(fonts.primary[0], FontId(0));
}

#[test]
fn labels_of_any_size_fit_the_cell_and_the_text_span_holds_them() {
    for scale in [0.6, 1.0, 1.4, 6.0] {
        let label = LabelFont {
            scale: Some(scale),
            ..proportional()
        };
        let mut fonts = stack(Some(label), None);
        let (metrics, span) = (fonts.metrics(), fonts.text_span());
        let face = button(&fonts, FaceStyle::Regular);
        assert!(face.size <= DEFAULT_FONT_SIZE * scale);
        if scale <= 1.0 {
            assert_eq!(face.size, DEFAULT_FONT_SIZE * scale);
        }
        let baseline = metrics.baseline as f32 - face.rise as f32;
        let (above, below) = fonts
            .reach_of(&fonts.labels.fonts[0].unwrap().faces, face.size)
            .unwrap();
        assert!(baseline - above >= 0.0, "{scale}: {face:?}");
        assert!(
            baseline + below <= metrics.height as f32,
            "{scale}: {face:?}"
        );
        assert!(span.top as f32 <= (baseline - above).max(0.0).ceil());
        assert!((span.top + span.height) as f32 >= (baseline + below).floor());

        if scale <= 1.0 {
            let capital = |fonts: &mut FontStack, font: FontId, size| {
                fonts.reach(font.0, size, std::iter::once('H')).unwrap().0
            };
            let own = baseline - capital(&mut fonts, face.font, face.size) / 2.0;
            let primary = fonts.primary[0];
            let terminal =
                metrics.baseline as f32 - capital(&mut fonts, primary, DEFAULT_FONT_SIZE) / 2.0;
            assert!((own - terminal).abs() <= 0.5, "{scale}: {own} {terminal}");
        }
    }
}

#[test]
fn a_changed_cell_moves_labels_with_the_text() {
    let mut fonts = stack(Some(proportional()), None);
    let before = button(&fonts, FaceStyle::Regular);
    fonts.update_cell(&crate::text::font::CellAdjust {
        line_height: 0.5,
        ..Default::default()
    });
    let after = button(&fonts, FaceStyle::Regular);
    assert!(after.size < before.size);
    fonts.update_cell(&crate::text::font::CellAdjust::default());
    assert_eq!(button(&fonts, FaceStyle::Regular), before);
}

#[test]
fn labels_are_shaped_with_the_fonts_own_widths_and_kerning() {
    let mut fonts = stack(Some(proportional()), None);
    let face = button(&fonts, FaceStyle::Regular);
    let mut shape = |text: &str| fonts.shape_label(face.font, face.size, text);
    assert!(shape("iiii").width * 2.0 < shape("WWWW").width);
    let pair = shape("AV").width;
    assert!(pair < shape("A").width + shape("V").width, "kerned");

    let label = shape("a b");
    let sources: Vec<usize> = label.glyphs.iter().map(|glyph| glyph.source).collect();
    assert_eq!(sources, [0, 1, 2]);
    assert_eq!(label.glyphs[2].end, label.width);
    assert!(label.glyphs.windows(2).all(|pair| pair[0].x < pair[1].x));
    let again = shape("a b");
    assert!(Rc::ptr_eq(&label, &again), "kept");
}

#[test]
fn labels_in_the_terminals_font_follow_its_ligatures_and_features() {
    let build = |ligatures, features: &[&str], family: Option<&str>| {
        let options = FontOptions {
            ligatures,
            features: features
                .iter()
                .map(|feature| crate::text::font::FontFeature::parse(feature).unwrap())
                .collect(),
            buttons: Some(LabelFont {
                family: family.map(str::to_owned),
                weight: Some(700),
                ..LabelFont::default()
            }),
            ..FontOptions::default()
        };
        FontStack::build_with(&options, None).unwrap()
    };
    let glyphs = |fonts: &mut FontStack| -> Vec<GlyphId> {
        let face = button(fonts, FaceStyle::Regular);
        let shaped = fonts.shape_label(face.font, face.size, "->");
        shaped.glyphs.iter().map(|glyph| glyph.glyph).collect()
    };
    let joined = glyphs(&mut build(true, &[], None));
    let apart = glyphs(&mut build(false, &[], None));
    assert_ne!(joined, apart);
    assert_eq!(glyphs(&mut build(true, &["-calt"], None)), apart);
    assert_eq!(glyphs(&mut build(false, &["+calt"], None)), joined);

    // A reload changes them without new fonts.
    let mut fonts = build(true, &[], None);
    assert_eq!(glyphs(&mut fonts), joined);
    fonts.update_shaping(&FontOptions {
        ligatures: false,
        ..FontOptions::default()
    });
    assert_eq!(glyphs(&mut fonts), apart);
}

/// The bundled emoji font has digits, but only as bitmaps.
#[test]
fn a_family_without_outlines_leaves_labels_in_the_terminals_font() {
    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let discovery = Discovery::synthetic(&fonts)
        .expect("label font tests need fixture discovery/libfontconfig");
    let options = FontOptions {
        buttons: Some(LabelFont {
            family: Some("Noto Color Emoji".to_owned()),
            ..LabelFont::default()
        }),
        ..FontOptions::default()
    };
    let mut fonts = FontStack::build_with(&options, Some(discovery)).unwrap();
    let face = button(&fonts, FaceStyle::Regular);
    let digit = fonts.map(face.font, '1').unwrap();
    assert!(fonts.rasterize_label(digit, 56, 0).is_some());
    assert_eq!(face.font, fonts.primary[0]);
}
