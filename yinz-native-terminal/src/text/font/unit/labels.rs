use super::*;
use crate::text::discovery::Discovery;
use crate::text::font::{ClusterRaster, DEFAULT_FONT_SIZE, EMOJI_FONT};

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
                size: None,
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
            size: Some(DEFAULT_FONT_SIZE * scale),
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

/// The bundled fonts, by discovery too.
fn bundled(options: FontOptions) -> FontStack {
    let fonts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/fonts");
    let discovery = Discovery::synthetic(&fonts)
        .expect("label font tests need fixture discovery/libfontconfig");
    FontStack::build_with(&options, Some(discovery)).unwrap()
}

#[test]
fn a_style_family_without_outlines_is_not_a_labels_font() {
    for weight in [None, Some(700)] {
        let mut fonts = bundled(FontOptions {
            bold_family: Some("Noto Color Emoji".to_owned()),
            buttons: Some(LabelFont {
                size: Some(12.0),
                weight,
                ..LabelFont::default()
            }),
            ..FontOptions::default()
        });
        let bold = button(&fonts, FaceStyle::Bold);
        let digit = fonts.map(bold.font, '1').unwrap();
        assert!(fonts.rasterize_label(digit, 48, 0).is_some());
        assert_eq!(bold.font, fonts.primary[FaceStyle::Bold.index()]);
        assert_eq!(bold.size, 12.0);
    }
}

#[test]
fn a_label_in_the_terminals_family_follows_its_ligatures_by_any_name() {
    let glyphs = |family: Option<&str>, label: &str, ligatures| -> Vec<GlyphId> {
        let mut fonts = bundled(FontOptions {
            family: family.map(str::to_owned),
            ligatures,
            buttons: Some(LabelFont {
                family: Some(label.to_owned()),
                ..LabelFont::default()
            }),
            ..FontOptions::default()
        });
        let face = button(&fonts, FaceStyle::Regular);
        let shaped = fonts.shape_label(face.font, face.size, "->");
        shaped.glyphs.iter().map(|glyph| glyph.glyph).collect()
    };
    let terminal = Some("Iosevka Term");
    let joined = glyphs(terminal, "Iosevka Term", true);
    let apart = glyphs(terminal, "Iosevka Term", false);
    assert_ne!(joined, apart);
    assert_eq!(glyphs(terminal, "iosevka TERM", false), apart);
    // Another font than the terminal's keeps its own.
    assert_eq!(glyphs(None, "Iosevka Term", false), joined);
}

/// Families such as DejaVu Sans have many emoji in one colour, and U+FE0F, which asks for all of them.
#[test]
fn an_emoji_that_other_text_has_in_color_is_not_drawn_in_a_label_font() {
    let fonts = stack(Some(proportional()), None);
    // The only font here with such characters. Which one it is does not matter.
    for (text, drawn) in [
        ("\u{2764}", true),
        ("\u{1f1e9}\u{1f1ea}", false),
        ("\u{1f44d}\u{1f3fb}", false),
    ] {
        let has_all = text
            .chars()
            .all(|character| fonts.map(EMOJI_FONT, character).is_some());
        assert!(has_all, "{text:?}");
        assert_eq!(fonts.draws(EMOJI_FONT, text), drawn, "{text:?}");
    }
}

#[test]
fn text_is_split_by_script_with_marks_on_their_bases() {
    let runs = |text: &str| -> Vec<(String, Script)> {
        script_runs(text)
            .into_iter()
            .map(|(run, script)| (text[run].to_owned(), script))
            .collect()
    };
    let expect = |parts: &[(&str, Script)]| {
        let text: String = parts.iter().map(|(part, _)| *part).collect();
        let parts: Vec<_> = parts
            .iter()
            .map(|(part, script)| ((*part).to_owned(), *script))
            .collect();
        assert_eq!(runs(&text), parts);
    };
    expect(&[]);
    expect(&[("12 -> ", Script::Common)]);
    expect(&[
        ("A ", Script::Latin),
        ("\u{915}\u{93f}", Script::Devanagari),
    ]);
    expect(&[
        ("(\u{915}\u{93f}) 1 ", Script::Devanagari),
        ("e\u{301}a, ", Script::Latin),
        ("\u{431}", Script::Cyrillic),
    ]);
    // A mark's own script counts only on a base without one.
    expect(&[("a\u{483}b", Script::Latin)]);
    expect(&[
        ("a ", Script::Latin),
        ("\u{25cc}\u{93f}", Script::Devanagari),
    ]);
}

#[test]
fn clusters_that_swash_never_finishes_are_shaped_in_cells_and_labels() {
    // The Noto fonts of both scripts insert a glyph before the base of these.
    for cluster in ["\u{1019}\u{1039}\u{101a}", "\u{1d9ff}\u{1da00}"] {
        let mut fonts = stack(None, None);
        let font = fonts.cluster_font(FaceStyle::Regular, cluster).unwrap();
        let cell = fonts.shape_cluster(font, cluster);
        assert!(!cell.is_empty());
        assert!(cell.iter().all(|glyph| glyph.glyph != 0));
        let label = fonts.shape_label(font, DEFAULT_FONT_SIZE, &format!("a{cluster}b"));
        let after = cluster.chars().count() + 1;
        let middle = label
            .glyphs
            .iter()
            .filter(|g| (1..after).contains(&g.source));
        assert!(middle.map(|g| g.glyph).eq(cell.iter().map(|g| g.glyph)));
        assert_eq!(label.glyphs.last().unwrap().source, after);
    }
}

#[test]
fn a_cluster_that_swash_panics_on_is_shaped_anyway() {
    use crate::text::font::{script_of, shaping::needs_harfrust};

    let mut fonts = stack(None, None);
    assert!(!needs_harfrust(
        Script::Khmer,
        "\u{1780}\u{17c1}\u{1780}\u{17c1}"
    ));
    // Two vowels that go before the letter confuse swash after a cluster with more glyphs.
    let clusters = ["\u{1780}\u{17c1}\u{17be}", "\u{1780}\u{17c1}\u{17c1}"];
    for cluster in clusters {
        assert!(needs_harfrust(script_of(cluster), cluster));
        let font = fonts.cluster_font(FaceStyle::Regular, cluster).unwrap();
        let glyphs = fonts.shape_cluster(font, cluster);
        assert!(glyphs.len() >= 3);
        assert!(glyphs.iter().all(|glyph| glyph.glyph != 0));
    }
    let text = clusters.concat();
    let font = fonts.cluster_font(FaceStyle::Regular, &text).unwrap();
    let label = fonts.shape_label(font, DEFAULT_FONT_SIZE, &text);
    assert!(label.glyphs.len() >= 6);
    assert!(label.glyphs.iter().all(|glyph| glyph.glyph != 0));
    let primary = fonts.primary[0];
    assert!(!fonts.shape_cluster(primary, "e\u{301}").is_empty());
}

#[test]
fn a_myanmar_vowel_apart_from_its_consonant_keeps_its_mark() {
    // The vowel has a cell of its own, and the mark belongs to that cell.
    let text = "\u{102c}\u{103a}";
    let mut fonts = stack(None, None);
    let font = fonts.cluster_font(FaceStyle::Regular, text).unwrap();
    assert_eq!(fonts.shape_cluster(font, text).len(), 2);
    assert!(matches!(
        fonts.rasterize_cluster(FaceStyle::Regular, text, 1),
        ClusterRaster::Sprite(_)
    ));
}

#[test]
fn scripts_of_one_label_are_shaped_one_after_another() {
    let mut fonts = stack(Some(LabelFont::default()), None);
    let face = button(&fonts, FaceStyle::Regular);
    let mut shape = |text: &str| fonts.shape_label(face.font, face.size, text);
    let (latin, cyrillic) = (shape("ab "), shape("\u{431}\u{432}"));
    let both = shape("ab \u{431}\u{432}");
    assert_eq!(both.width, latin.width + cyrillic.width);
    let sources: Vec<usize> = both.glyphs.iter().map(|glyph| glyph.source).collect();
    assert_eq!(sources, [0, 1, 2, 3, 4]);
    let moved = cyrillic.glyphs.iter().map(|glyph| LabelGlyph {
        source: glyph.source + 3,
        x: glyph.x + latin.width,
        end: glyph.end + latin.width,
        ..*glyph
    });
    assert_eq!(both.glyphs[3..], moved.collect::<Vec<_>>());
}
