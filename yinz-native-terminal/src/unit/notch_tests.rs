use super::*;

fn band(width: u32, height: u32, window_width: u32) -> NotchBand {
    NotchBand {
        notch: NotchGeometry { width, height },
        window_width,
        session_rows: 1,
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
fn notch_band_is_at_least_one_cell_and_centres_the_first_row() {
    let notch = band(330, 64, 2560);
    assert_eq!(notch.height(30), 64);
    assert_eq!(notch.first_row_y(30), 17);
    assert_eq!(notch.height(80), 80);
    assert_eq!(notch.first_row_y(80), 0);
}

#[test]
fn notch_band_holds_only_whole_rows_the_session_laid_out() {
    let notch = |session_rows| NotchBand {
        session_rows,
        ..band(330, 64, 2560)
    };
    for (cell, capacity) in [
        (80, 1),
        (64, 1),
        (35, 1),
        (33, 1),
        (32, 2),
        (31, 2),
        (21, 3),
        (16, 4),
    ] {
        assert_eq!(notch(1).capacity(cell), capacity, "cell {cell}");
        // The band never grows to make room for another row.
        assert_eq!(notch(9).height(cell), cell.max(64), "cell {cell}");
        assert_eq!(notch(9).rows(cell), capacity, "cell {cell}");
        // Until the session answers, and when it lays out fewer, the rest stays one row.
        assert_eq!(notch(1).rows(cell), 1, "cell {cell}");
        assert_eq!(notch(0).rows(cell), 1, "cell {cell}");
    }
    assert_eq!(notch(2).rows_height(30), 60);
    assert_eq!(notch(2).first_row_y(30), 2);
    assert_eq!(notch(2).first_row_y(32), 0);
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
