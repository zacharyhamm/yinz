use super::*;

/// A band for letters that fill their cells, so that no row can be tightened.
fn band(width: u32, height: u32, window_width: u32) -> NotchBand {
    NotchBand {
        notch: NotchGeometry { width, height },
        window_width,
        compact: None,
        multirow: true,
        text: TextSpan {
            top: 0,
            height: u32::MAX / 2,
        },
        gap: 1,
        most_rows: u32::MAX,
        group_row: false,
    }
}

/// Rows give up the blank space around their letters when that fits more of them.
#[test]
fn notch_band_tightens_rows_to_fit_more_of_them() {
    let band = band(330, 64, 2560);
    // The usual proportions of a cell: letters take about three quarters of it.
    let tight = |cell: u32| NotchBand {
        text: TextSpan {
            top: cell / 6,
            height: (cell * 3).div_ceil(4),
        },
        gap: 2,
        ..band
    };
    for (cell, rows, pitch) in [
        (80, 1, 80),
        (42, 1, 42),
        (41, 2, 32),
        (33, 2, 32),
        (32, 2, 32),
        (26, 3, 21),
        (22, 3, 21),
    ] {
        let band = tight(cell);
        assert_eq!(
            (band.rows(cell), band.row_pitch(cell)),
            (rows, pitch),
            "{cell}"
        );
    }
    for cell in 4..100 {
        let tight = tight(cell);
        let (rows, pitch, crop) = (
            tight.rows(cell),
            tight.row_pitch(cell),
            tight.row_crop(cell),
        );
        assert!(rows >= band.rows(cell), "{cell}");
        assert!(pitch <= cell && crop <= cell - pitch, "{cell}");
        assert!(tight.rows_height(cell) <= tight.height(cell), "{cell}");
        assert!(crop <= tight.text.top, "{cell}: letters are cut above");
        assert!(
            crop + pitch >= tight.text.top + tight.text.height,
            "{cell}: letters are cut below"
        );
        let one_row = NotchBand {
            multirow: false,
            ..tight
        };
        assert_eq!((one_row.rows(cell), one_row.row_pitch(cell)), (1, cell));
    }
}

#[test]
fn notch_band_holds_the_rows_that_fit() {
    let band = band(330, 64, 2560);
    for (cell, rows, first_row) in [(80, 1, 0), (64, 1, 0), (33, 1, 15), (32, 2, 0), (20, 3, 2)] {
        assert_eq!(band.rows(cell), rows, "{cell}");
        assert_eq!(band.first_row_y(cell), first_row, "{cell}");
    }
    // A session from before cutout rows keeps one row there.
    let one_row = NotchBand {
        multirow: false,
        ..band
    };
    assert_eq!((one_row.rows(20), one_row.first_row_y(20)), (1, 22));
}

/// The bundled font gets its second row at sizes where two whole cells are too tall.
#[test]
fn notch_band_fits_two_rows_of_the_bundled_font_in_a_measured_notch() {
    use crate::text::font::FontStack;

    let mut tallest = 0;
    for size in 16..48 {
        let fonts = FontStack::embedded(size as f32).unwrap();
        let (metrics, text) = (fonts.metrics(), fonts.text_span());
        let band = NotchBand {
            text,
            gap: metrics.stroke,
            ..band(330, 64, 2560)
        };
        let rows = band.rows(metrics.height);
        assert!(band.row_pitch(metrics.height) >= text.height.min(metrics.height));
        if rows == 2 {
            tallest = metrics.height;
        }
    }
    assert!((33..=37).contains(&tallest), "{tallest}");
}

#[test]
fn notch_band_leaves_room_for_compact_tab_bar_letters() {
    use crate::text::font::{points_to_pixels, FaceStyle, FontStack};

    let normal = FontStack::embedded(points_to_pixels(10.1)).unwrap();
    let mut compact = FontStack::embedded(points_to_pixels(10.1 * 0.8)).unwrap();
    let height = normal.metrics().height;
    let cell = compact.metrics().height;
    let text = compact.text_span().height;
    let plain = NotchBand {
        text: normal.text_span(),
        gap: normal.metrics().stroke,
        ..band(330, 64, 2560)
    };
    assert_eq!(plain.rows(height), 4);
    assert_eq!(4 * height / cell, 5);
    let clipped_pitch = 64 / 5;
    assert!(clipped_pitch < text);
    for letter in "gpyj".chars() {
        let glyph = compact.lookup(FaceStyle::Bold, letter).unwrap();
        let bitmap = compact.rasterize(glyph, 1).unwrap();
        let bottom = compact.metrics().baseline as i32 - bitmap.top + bitmap.height as i32;
        assert!(
            bottom > clipped_pitch as i32 && bottom <= text as i32,
            "{letter}"
        );
    }
    let fitted = NotchBand {
        compact: Some((cell, text)),
        ..plain
    };
    assert_eq!(fitted.rows(height), 3);
    for pixels in 1..=128 {
        let band = NotchBand {
            notch: NotchGeometry {
                width: 330,
                height: pixels,
            },
            ..fitted
        };
        let rows = band.rows(height);
        for overlap in 1..=rows {
            let available = if overlap == rows {
                band.height(height)
            } else {
                overlap * band.row_pitch(height)
            };
            let count = overlap * height / cell;
            assert!(available / count >= text, "{pixels}, {overlap} of {rows}");
        }
    }
}

#[test]
fn notch_detection_reads_the_first_display_controller_and_model() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    std::fs::write(
        base.join("model"),
        b"Apple MacBook Air (13-inch, M2, 2022)\0",
    )
    .unwrap();
    std::fs::create_dir_all(base.join("soc/dcpext@0")).unwrap();
    std::fs::create_dir_all(base.join("soc/dcp@231c00000")).unwrap();
    std::fs::create_dir_all(base.join("soc/gpu@0")).unwrap();
    std::fs::write(
        base.join("soc/dcp@231c00000/apple,notch-height"),
        64u32.to_be_bytes(),
    )
    .unwrap();
    std::fs::write(
        base.join("soc/gpu@0/apple,notch-height"),
        99u32.to_be_bytes(),
    )
    .unwrap();

    // A driver without the parameter says nothing about the notch area.
    let detected = DetectedNotch::detect_in(base, &base.join("show_notch"));
    assert_eq!(
        detected,
        DetectedNotch {
            height: Some(64),
            model: Some("Apple MacBook Air (13-inch, M2, 2022)".to_owned()),
        }
    );
    assert_eq!(
        detected.geometry(&TerminalConfig::default(), 1.5, 1.0),
        Some(NotchGeometry {
            width: 330,
            height: 64
        })
    );

    // The device tree keeps the height even when the driver crops the notch off the display.
    let show_notch = base.join("show_notch");
    std::fs::write(&show_notch, "Y\n").unwrap();
    assert_eq!(DetectedNotch::detect_in(base, &show_notch), detected);
    std::fs::write(&show_notch, "N\n").unwrap();
    let cropped = DetectedNotch::detect_in(base, &show_notch);
    assert_eq!(cropped.height, None);
    assert_eq!(cropped.geometry(&TerminalConfig::default(), 1.5, 1.0), None);
}

#[test]
fn notch_detection_without_a_device_tree_finds_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let show_notch = dir.path().join("show_notch");
    let detected = DetectedNotch::detect_in(dir.path(), &show_notch);
    assert_eq!(detected, DetectedNotch::default());
    assert_eq!(
        detected.geometry(&TerminalConfig::default(), 2.0, 1.0),
        None
    );
    // A zero height is no notch.
    std::fs::create_dir_all(dir.path().join("soc/dcp@0")).unwrap();
    std::fs::write(
        dir.path().join("soc/dcp@0/apple,notch-height"),
        0u32.to_be_bytes(),
    )
    .unwrap();
    assert_eq!(
        DetectedNotch::detect_in(dir.path(), &show_notch).height,
        None
    );
}

#[test]
fn notch_settings_override_detection_in_logical_pixels() {
    let detected = DetectedNotch {
        height: Some(64),
        model: Some("Unknown laptop".to_owned()),
    };
    // An unknown model has no width until the setting gives one.
    assert_eq!(
        detected.geometry(&TerminalConfig::default(), 1.5, 1.0),
        None
    );
    let settings = TerminalConfig {
        notch_width: Some(200.0),
        ..TerminalConfig::default()
    };
    assert_eq!(
        detected.geometry(&settings, 1.5, 1.0),
        Some(NotchGeometry {
            width: 300,
            height: 64
        })
    );
    let settings = TerminalConfig {
        notch_width: Some(200.0),
        notch_height: Some(30.0),
        ..TerminalConfig::default()
    };
    assert_eq!(
        detected.geometry(&settings, 2.0, 1.0),
        Some(NotchGeometry {
            width: 400,
            height: 60
        })
    );
    let settings = TerminalConfig {
        notch_width: Some(0.0),
        ..TerminalConfig::default()
    };
    assert_eq!(detected.geometry(&settings, 2.0, 1.0), None);
}

/// A 2560-wide panel at 1.5 shown through a surface drawn at 2 is 3414 window pixels wide:
/// detected panel pixels grow with it, while logical settings already follow the scale.
#[test]
fn detected_notch_follows_a_surface_the_compositor_shrinks() {
    let detected = DetectedNotch {
        height: Some(64),
        model: Some("Apple MacBook Air (13-inch, M2, 2022)".to_owned()),
    };
    let ratio = 3414.0 / 2560.0;
    assert_eq!(
        detected.geometry(&TerminalConfig::default(), 2.0, ratio),
        Some(NotchGeometry {
            width: 440,
            height: 85
        })
    );
    let settings = TerminalConfig {
        notch_width: Some(220.0),
        ..TerminalConfig::default()
    };
    assert_eq!(
        detected.geometry(&settings, 2.0, ratio),
        Some(NotchGeometry {
            width: 440,
            height: 85
        })
    );
    // A window a pixel short of the panel keeps the measured size.
    assert_eq!(
        detected.geometry(&TerminalConfig::default(), 1.5, 2559.0 / 2560.0),
        Some(NotchGeometry {
            width: 330,
            height: 64
        })
    );
}

#[test]
fn notch_band_is_at_least_one_cell_and_centres_its_rows() {
    let notch = band(330, 64, 2560);
    assert_eq!(notch.height(30), 64);
    assert_eq!(notch.first_row_y(30), 2, "two rows");
    assert_eq!(notch.first_row_y(40), 12, "one row");
    assert_eq!(notch.height(80), 80);
    assert_eq!(notch.first_row_y(80), 0);
}

#[test]
fn notch_cutout_covers_every_column_the_notch_touches() {
    let notch = band(330, 64, 2560);
    assert_eq!(notch.notch_span(), (1115, 1445));
    // Grid at x = 10 with 20 px cells: 1105 / 20 = 55.25 -> column 55 is partly
    // covered; 1435 / 20 = 71.75 -> column 71 is the last one touched.
    assert_eq!(notch.cutout(10, 20, 127), Some((55, 72)));
    // Exact cell edges include no extra column.
    assert_eq!(notch.cutout(15, 10, 254), Some((110, 143)));
    // A grid that ends before the notch, or starts after it, has no cutout.
    assert_eq!(notch.cutout(0, 20, 50), None);
    assert_eq!(notch.cutout(1500, 20, 50), None);
    // A grid starting inside the notch begins its cutout at column 0.
    assert_eq!(notch.cutout(1200, 20, 50), Some((0, 13)));
}

#[test]
fn notch_mode_applies_only_to_a_built_in_panel() {
    for name in [
        None,
        Some("eDP-1"),
        Some("LVDS-1"),
        Some("DSI-1"),
        Some("Built-in Retina Display"),
    ] {
        assert!(builtin_panel(name), "{name:?}");
    }
    for name in ["DP-1", "HDMI-A-1", "DVI-D-1", "Unknown-1"] {
        assert!(!builtin_panel(Some(name)), "{name}");
    }
}

#[test]
fn tall_tabs_are_as_high_as_the_notch_where_that_is_known() {
    let detected = DetectedNotch {
        height: Some(64),
        model: None,
    };
    let none = TerminalConfig::default();
    let set = |height| TerminalConfig {
        notch_height: Some(height),
        ..TerminalConfig::default()
    };
    let built_in = |pixel_ratio| Panel::BuiltIn { pixel_ratio };
    let other = |built_in_scale| Panel::Other { built_in_scale };
    for (settings, scale, panel, height) in [
        (&none, 2.0, built_in(1.0), Some(64)),
        (&none, 2.0, built_in(3414.0 / 2560.0), Some(85)),
        // The same logical height on another monitor, if the panel's scale is known.
        (&none, 1.0, other(Some(2.0)), Some(32)),
        (&none, 1.5, other(Some(2.0)), Some(48)),
        (&none, 1.0, other(Some(1.5)), Some(43)),
        (&none, 1.0, other(None), None),
        (&none, 1.0, other(Some(0.0)), None),
        (&set(30.0), 1.5, built_in(1.0), Some(45)),
        (&set(30.0), 1.5, other(None), Some(45)),
        (&set(0.0), 1.5, built_in(1.0), None),
    ] {
        assert_eq!(
            detected.tall_height(settings, scale, panel),
            height,
            "{scale} {panel:?}"
        );
    }
    let unknown = DetectedNotch::default();
    assert_eq!(unknown.tall_height(&none, 2.0, built_in(1.0)), None);
    assert_eq!(unknown.tall_height(&none, 2.0, other(Some(2.0))), None);
    assert_eq!(
        unknown.tall_height(&set(30.0), 2.0, built_in(1.0)),
        Some(60)
    );
}

#[test]
fn a_tall_band_has_no_more_than_its_most_rows() {
    // Three rows of these letters fit in two cells.
    let loose = NotchBand {
        text: TextSpan { top: 6, height: 18 },
        notch: NotchBand::tall(60),
        ..band(0, 60, 2560)
    };
    assert_eq!(loose.rows(30), 3);
    let two = NotchBand {
        most_rows: 2,
        ..loose
    };
    assert_eq!(
        (two.rows(30), two.row_pitch(30), two.height(30)),
        (2, 30, 60)
    );
}

/// The row for the groups takes exactly a cell, and no letters are cut for it.
#[test]
fn a_tall_band_adds_a_cell_for_the_group_row() {
    use crate::text::font::{points_to_pixels, FontStack};

    let mut added = 0;
    for points in 8..30 {
        let normal = FontStack::embedded(points_to_pixels(points as f32)).unwrap();
        let compact = FontStack::embedded(points_to_pixels(points as f32 * 0.8)).unwrap();
        let cell = normal.metrics().height;
        let (small, letters) = (compact.metrics().height, compact.text_span().height);
        for compact in [None, Some((small, letters))] {
            for height in 1..=128 {
                let plain = NotchBand {
                    notch: NotchBand::tall(height),
                    text: normal.text_span(),
                    gap: normal.metrics().stroke,
                    compact,
                    ..band(0, height, 2560)
                };
                let grouped = NotchBand {
                    group_row: true,
                    ..plain
                };
                let case = format!("{points} points, {height} pixels, {compact:?}");
                let extra = grouped.rows(cell) - plain.rows(cell);
                assert!(extra <= 1, "{case}");
                assert!(compact.is_some() || extra == 1, "{case}");
                assert_eq!(
                    grouped.height(cell),
                    plain.height(cell) + extra * cell,
                    "{case}"
                );
                if extra == 0 {
                    continue;
                }
                added += 1;
                let pitch = grouped.row_pitch(cell);
                assert!(pitch >= plain.row_pitch(cell), "{case}");
                assert!(grouped.rows_height(cell) <= grouped.height(cell), "{case}");
                if compact.is_some() {
                    for rows in 1..=grouped.rows(cell) {
                        assert!(rows * cell / small * letters <= rows * pitch, "{case}");
                    }
                }
            }
        }
    }
    assert!(added > 4000, "{added}");
}
