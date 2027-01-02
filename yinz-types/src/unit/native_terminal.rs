use super::*;

#[test]
fn background_overrides_match_the_whole_ssh_destination() {
    let mut config = TerminalConfig::default();
    let omitted = serde_json::to_value(&config).unwrap();
    assert!(omitted.get("remote_background_images").is_none());
    assert_eq!(config.background_image_for(Some("mimir")), None);
    config.remote_background_images = Some(
        [
            ("mimir".into(), "~/winter.png".into()),
            ("user@mimir".into(), "~/spring.jpg".into()),
            ("zeus".into(), " ".into()),
        ]
        .into(),
    );
    assert_eq!(
        config.background_image_for(Some("mimir")),
        Some("~/winter.png")
    );
    config.background_image = Some("/default.jpg".into());
    for host in [
        None,
        Some("MIMIR"),
        Some("mimir.example"),
        Some("other@mimir"),
    ] {
        assert_eq!(config.background_image_for(host), Some("/default.jpg"));
    }
    assert_eq!(
        config.background_image_for(Some("user@mimir")),
        Some("~/spring.jpg")
    );
    assert_eq!(config.background_image_for(Some("zeus")), None);
    let encoded = serde_json::to_string(&config).unwrap();
    assert_eq!(
        serde_json::from_str::<TerminalConfig>(&encoded).unwrap(),
        config
    );
}

#[test]
fn font_spellings_serialize_canonically_and_preserve_blank_resets() {
    for spelling in ["font", "font_family"] {
        for family in ["Iosevka Term", "", "  "] {
            let value = serde_json::json!({spelling: family, "font_bold": family,
                "font_italic": family, "font_bold_italic": family});
            let config: TerminalConfig = serde_json::from_value(value).unwrap();
            assert_eq!(config.font_family.as_deref(), Some(family));
            let serialized = serde_json::to_value(&config).unwrap();
            assert_eq!(serialized["font"], family);
            assert!(serialized.get("font_family").is_none());
            assert_eq!(
                serde_json::from_value::<TerminalConfig>(serialized).unwrap(),
                config
            );
        }
    }
    assert_eq!(TerminalConfig::default().font_family, None);
}

#[test]
fn duplicate_aliases_are_rejected_in_either_order_even_when_equal() {
    for text in [
        r#"{"font":"a","font_family":"a"}"#,
        r#"{"font_family":"b","font":"a"}"#,
        r#"{"font":"a","font_family":"b"}"#,
        r#"{"font_family":"a","font":"a"}"#,
    ] {
        assert!(
            serde_json::from_str::<TerminalConfig>(text).is_err(),
            "{text}"
        );
    }
}

#[test]
fn ligature_spellings_share_one_optional_boolean_and_canonical_output() {
    assert_eq!(TerminalConfig::default().font_ligatures, None);
    for name in ["ligatures", "font_ligatures"] {
        for enabled in [false, true] {
            let config: TerminalConfig =
                serde_json::from_value(serde_json::json!({name: enabled})).unwrap();
            assert_eq!(config.font_ligatures, Some(enabled));
            let value = serde_json::to_value(&config).unwrap();
            assert_eq!(value["ligatures"], enabled);
            assert!(value.get("font_ligatures").is_none());
            assert_eq!(
                serde_json::from_value::<TerminalConfig>(value).unwrap(),
                config
            );
        }
        // Option accepts null as omission in the shared model; KDL requires a boolean.
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(serde_json::json!({name: null}))
                .unwrap()
                .font_ligatures,
            None
        );
        for value in [
            serde_json::json!("true"),
            serde_json::json!(1),
            serde_json::json!([]),
        ] {
            assert!(
                serde_json::from_value::<TerminalConfig>(serde_json::json!({name: value})).is_err()
            );
        }
        for other in ["ligatures", "font_ligatures"] {
            for enabled in [false, true] {
                let text = format!("{{\"{name}\":true,\"{other}\":{enabled}}}");
                assert!(
                    serde_json::from_str::<TerminalConfig>(&text).is_err(),
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn cell_metrics_preserve_omission_and_explicit_defaults_in_roundtrips() {
    let default = TerminalConfig::default();
    assert_eq!((default.cell_width, default.line_height), (None, None));
    for name in ["cell_width", "line_height"] {
        for multiplier in [0.5, 1.0, 1.25, 3.0] {
            let config: TerminalConfig =
                serde_json::from_value(serde_json::json!({name: multiplier})).unwrap();
            let value = serde_json::to_value(&config).unwrap();
            assert_eq!(value[name], multiplier);
            assert_eq!(
                serde_json::from_value::<TerminalConfig>(value).unwrap(),
                config
            );
        }
        for value in ["true", "\"1.25\"", "[]", "{}"] {
            assert!(
                serde_json::from_str::<TerminalConfig>(&format!("{{{name:?}:{value}}}")).is_err()
            );
        }
        for next in [1.0, 1.5] {
            assert!(serde_json::from_str::<TerminalConfig>(&format!(
                "{{{name:?}:1.0,{name:?}:{next}}}"
            ))
            .is_err());
        }
    }
}

#[test]
fn font_features_preserve_omission_empty_and_ordered_lists() {
    assert_eq!(TerminalConfig::default().font_features, None);
    let omitted: TerminalConfig = serde_json::from_value(serde_json::json!({})).unwrap();
    assert_eq!(omitted.font_features, None);
    assert_eq!(
        serde_json::from_value::<TerminalConfig>(serde_json::json!({"font_features": null}))
            .unwrap()
            .font_features,
        None
    );
    for list in [
        vec![],
        vec!["ss01"],
        vec!["ss01", "zero", "-calt", "+dlig"],
        vec!["calt", "-calt"],
    ] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({ "font_features": list })).unwrap();
        let expected: Vec<String> = list.iter().map(|tag| tag.to_string()).collect();
        assert_eq!(config.font_features.as_ref(), Some(&expected));
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["font_features"], serde_json::json!(list));
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(value).unwrap(),
            config
        );
    }
    for value in [
        serde_json::json!("ss01"),
        serde_json::json!(true),
        serde_json::json!([1]),
        serde_json::json!([["ss01"]]),
        serde_json::json!({"ss01": true}),
    ] {
        assert!(serde_json::from_value::<TerminalConfig>(
            serde_json::json!({"font_features": value})
        )
        .is_err());
    }
    assert!(serde_json::from_value::<TerminalConfig>(
        serde_json::json!({"font_feature": ["ss01"]})
    )
    .is_err());
}

#[test]
fn font_feature_entries_follow_the_pinned_syntax() {
    assert_eq!(parse_font_feature("ss01"), Some((*b"ss01", 1)));
    assert_eq!(parse_font_feature("+dlig"), Some((*b"dlig", 1)));
    assert_eq!(parse_font_feature("-calt"), Some((*b"calt", 0)));
    assert_eq!(parse_font_feature("!~#$"), Some((*b"!~#$", 1)));
    for text in [
        "",
        "+",
        "-",
        "ss1",
        "ss011",
        "--calt",
        "+-calt",
        "ss 1",
        "cv01=2",
        "c\u{e9}lt",
        "\u{e9}\u{e9}",
        "ss0\t",
    ] {
        assert_eq!(parse_font_feature(text), None, "{text:?}");
    }
}

#[test]
fn baseline_offset_optional_integer_roundtrips_without_losing_zero() {
    for text in ["{}", r#"{"baseline_offset":null}"#] {
        assert_eq!(
            serde_json::from_str::<TerminalConfig>(text)
                .unwrap()
                .baseline_offset,
            None
        );
    }
    for offset in [-64, -2, 0, 2, 64] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({"baseline_offset":offset})).unwrap();
        assert_eq!(config.baseline_offset, Some(offset));
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["baseline_offset"], offset);
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(value).unwrap(),
            config
        );
    }
    for bad in [
        "2.0",
        "true",
        "\"2\"",
        "[]",
        "{}",
        "2147483648",
        "-2147483649",
    ] {
        assert!(
            serde_json::from_str::<TerminalConfig>(&format!("{{\"baseline_offset\":{bad}}}"))
                .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn underline_metrics_optional_integers_roundtrip_independently() {
    let omitted: TerminalConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(
        (omitted.underline_offset, omitted.underline_thickness),
        (None, None)
    );
    for (offset, thickness) in [
        (Some(0), None),
        (None, Some(0)),
        (Some(-64), Some(64)),
        (Some(64), Some(-64)),
    ] {
        let config: TerminalConfig = serde_json::from_value(serde_json::json!({
            "underline_offset": offset, "underline_thickness": thickness,
        }))
        .unwrap();
        assert_eq!(
            (config.underline_offset, config.underline_thickness),
            (offset, thickness)
        );
        let serialized = serde_json::to_value(&config).unwrap();
        assert_eq!(serialized["underline_offset"], serde_json::json!(offset));
        assert_eq!(
            serialized["underline_thickness"],
            serde_json::json!(thickness)
        );
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(serialized).unwrap(),
            config
        );
    }
    for name in ["underline_offset", "underline_thickness"] {
        for value in ["2.0", "true", "\"2\"", "2147483648"] {
            assert!(
                serde_json::from_str::<TerminalConfig>(&format!("{{{name:?}:{value}}}")).is_err()
            );
        }
    }
}

#[test]
fn cursor_trail_optional_boolean_roundtrips() {
    assert_eq!(TerminalConfig::default().cursor_trail, None);
    for text in ["{}", r#"{"cursor_trail":null}"#] {
        assert_eq!(
            serde_json::from_str::<TerminalConfig>(text)
                .unwrap()
                .cursor_trail,
            None
        );
    }
    for enabled in [false, true] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({"cursor_trail": enabled})).unwrap();
        assert_eq!(config.cursor_trail, Some(enabled));
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["cursor_trail"], enabled);
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(value).unwrap(),
            config
        );
    }
    for bad in ["1", "0", "\"true\"", "[]", "{}"] {
        assert!(
            serde_json::from_str::<TerminalConfig>(&format!("{{\"cursor_trail\":{bad}}}")).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn cursor_unfocused_hollow_optional_boolean_roundtrips() {
    let default = TerminalConfig::default();
    assert_eq!(default.cursor_unfocused_hollow, None);
    assert!(default.cursor_unfocused_hollow_enabled());
    for text in ["{}", r#"{"cursor_unfocused_hollow":null}"#] {
        let config = serde_json::from_str::<TerminalConfig>(text).unwrap();
        assert_eq!(config.cursor_unfocused_hollow, None);
        assert!(config.cursor_unfocused_hollow_enabled());
    }
    for enabled in [false, true] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({"cursor_unfocused_hollow": enabled}))
                .unwrap();
        assert_eq!(config.cursor_unfocused_hollow, Some(enabled));
        assert_eq!(config.cursor_unfocused_hollow_enabled(), enabled);
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["cursor_unfocused_hollow"], enabled);
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(value).unwrap(),
            config
        );
    }
    for bad in ["1", "0", "\"true\"", "[]", "{}"] {
        assert!(
            serde_json::from_str::<TerminalConfig>(&format!(
                "{{\"cursor_unfocused_hollow\":{bad}}}"
            ))
            .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn retired_clipboard_publisher_is_read_only() {
    for value in ["true", "false", "null"] {
        let config: TerminalConfig =
            serde_json::from_str(&format!(r#"{{"clipboard_publisher":{value},"padding":2}}"#))
                .unwrap();
        assert_eq!(config.padding, Some(2.0));
        assert!(serde_json::to_value(config)
            .unwrap()
            .get("clipboard_publisher")
            .is_none());
    }
    assert!(serde_json::from_str::<TerminalConfig>(r#"{"unknown":true}"#).is_err());
    for bad in ["1", "0", "\"true\"", "[]", "{}"] {
        assert!(
            serde_json::from_str::<TerminalConfig>(&format!("{{\"clipboard_publisher\":{bad}}}"))
                .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn smooth_scrolling_settings_default_and_roundtrip() {
    let default = TerminalConfig::default();
    assert_eq!(
        (default.smooth_scrolling, default.scroll_animation_duration),
        (None, None)
    );
    assert!(default.smooth_scrolling_enabled());
    assert_eq!(
        default.scroll_animation_duration_ms(),
        DEFAULT_SCROLL_ANIMATION_MS
    );
    assert_eq!(DEFAULT_SCROLL_ANIMATION_MS, 100);
    let config: TerminalConfig = serde_json::from_value(
        serde_json::json!({"smooth_scrolling": false, "scroll_animation_duration": 250}),
    )
    .unwrap();
    assert!(!config.smooth_scrolling_enabled());
    assert_eq!(config.scroll_animation_duration_ms(), 250);
    let value = serde_json::to_value(&config).unwrap();
    assert_eq!(value["smooth_scrolling"], false);
    assert_eq!(value["scroll_animation_duration"], 250);
    assert_eq!(
        serde_json::from_value::<TerminalConfig>(value).unwrap(),
        config
    );
    for bad in [
        r#"{"smooth_scrolling":1}"#,
        r#"{"scroll_animation_duration":-1}"#,
        r#"{"scroll_animation_duration":"100"}"#,
    ] {
        assert!(
            serde_json::from_str::<TerminalConfig>(bad).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn scroll_momentum_settings_default_and_roundtrip() {
    let default = TerminalConfig::default();
    assert!(default.scroll_momentum_enabled());
    assert_eq!(default.scroll_momentum_friction_or_default(), 2.0);
    // A window or server from before these settings rejects names it does not know.
    let value = serde_json::to_value(&default).unwrap();
    assert!(value.get("scroll_momentum").is_none());
    assert!(value.get("scroll_momentum_friction").is_none());
    let text = r#"{"scroll_momentum":false,"scroll_momentum_friction":4.5}"#;
    let config: TerminalConfig = serde_json::from_str(text).unwrap();
    assert!(!config.scroll_momentum_enabled());
    assert_eq!(config.scroll_momentum_friction_or_default(), 4.5);
    let value = serde_json::to_value(&config).unwrap();
    assert_eq!(value["scroll_momentum"], false);
    assert_eq!(value["scroll_momentum_friction"], 4.5);
    assert_eq!(
        serde_json::from_value::<TerminalConfig>(value).unwrap(),
        config
    );
    for bad in [
        r#"{"scroll_momentum":1}"#,
        r#"{"scroll_momentum_friction":"2"}"#,
    ] {
        assert!(
            serde_json::from_str::<TerminalConfig>(bad).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn padding_sides_prefer_side_then_shorthand_then_zero() {
    let config = TerminalConfig::default();
    assert_eq!(config.padding_sides(), PaddingSides::default());
    assert!(!config.padding_balance_enabled());

    let shorthand = TerminalConfig {
        padding: Some(4.0),
        ..Default::default()
    };
    assert_eq!(
        shorthand.padding_sides(),
        PaddingSides {
            top: 4.0,
            right: 4.0,
            bottom: 4.0,
            left: 4.0
        }
    );

    let side_only = TerminalConfig {
        padding_left: Some(2.5),
        ..Default::default()
    };
    assert_eq!(
        side_only.padding_sides(),
        PaddingSides {
            left: 2.5,
            ..Default::default()
        }
    );

    let mixed = TerminalConfig {
        padding: Some(4.0),
        padding_top: Some(1.0),
        padding_right: Some(0.0),
        padding_bottom: Some(7.5),
        ..Default::default()
    };
    assert_eq!(
        mixed.padding_sides(),
        PaddingSides {
            top: 1.0,
            right: 0.0,
            bottom: 7.5,
            left: 4.0
        }
    );

    for (value, enabled) in [(None, false), (Some(false), false), (Some(true), true)] {
        let config = TerminalConfig {
            padding_balance: value,
            ..Default::default()
        };
        assert_eq!(config.padding_balance_enabled(), enabled);
    }
}

#[test]
fn padding_keys_serialize_independently() {
    let config = TerminalConfig {
        padding: Some(4.0),
        padding_left: Some(0.0),
        padding_balance: Some(true),
        ..Default::default()
    };
    let value = serde_json::to_value(&config).unwrap();
    assert_eq!(value["padding"], 4.0);
    assert_eq!(value["padding_left"], 0.0);
    assert!(value["padding_top"].is_null());
    assert_eq!(value["padding_balance"], true);
    assert_eq!(
        serde_json::from_value::<TerminalConfig>(value).unwrap(),
        config
    );
    assert!(serde_json::from_str::<TerminalConfig>(r#"{"padding_x":1}"#).is_err());
}

#[test]
fn padding_color_defaults_to_background_and_serializes_lowercase() {
    assert_eq!(TerminalConfig::default().padding_color, None);
    assert_eq!(
        TerminalConfig::default().padding_color_mode(),
        PaddingColor::Background
    );
    for (mode, spelling) in [
        (PaddingColor::Background, "background"),
        (PaddingColor::Extend, "extend"),
    ] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({"padding_color": spelling})).unwrap();
        assert_eq!(config.padding_color, Some(mode));
        assert_eq!(config.padding_color_mode(), mode);
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["padding_color"], spelling);
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(value).unwrap(),
            config
        );
    }
    for value in [
        serde_json::json!("mirror"),
        serde_json::json!("Extend"),
        serde_json::json!(true),
        serde_json::json!(1),
    ] {
        assert!(
            serde_json::from_value::<TerminalConfig>(serde_json::json!({"padding_color": value}))
                .is_err(),
            "{value}"
        );
    }
}

#[test]
fn minimum_contrast_defaults_to_off_and_roundtrips() {
    assert_eq!(TerminalConfig::default().minimum_contrast, None);
    assert_eq!(TerminalConfig::default().minimum_contrast_ratio(), 1.0);
    assert_eq!((MIN_CONTRAST, MAX_CONTRAST), (1.0, 21.0));
    for text in ["{}", r#"{"minimum_contrast":null}"#] {
        assert_eq!(
            serde_json::from_str::<TerminalConfig>(text)
                .unwrap()
                .minimum_contrast,
            None
        );
    }
    for (value, ratio) in [
        (serde_json::json!(4.5), 4.5),
        (serde_json::json!(21), 21.0),
        (serde_json::json!(1), 1.0),
    ] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({"minimum_contrast": value})).unwrap();
        assert_eq!(config.minimum_contrast, Some(ratio));
        assert_eq!(config.minimum_contrast_ratio(), ratio);
        let serialized = serde_json::to_value(&config).unwrap();
        assert_eq!(serialized["minimum_contrast"], ratio);
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(serialized).unwrap(),
            config
        );
    }
    for bad in ["true", "\"4.5\"", "[]", "{}"] {
        assert!(
            serde_json::from_str::<TerminalConfig>(&format!("{{\"minimum_contrast\":{bad}}}"))
                .is_err(),
            "{bad}"
        );
    }
    for spelling in ["min_contrast", "minimum-contrast", "contrast"] {
        assert!(
            serde_json::from_value::<TerminalConfig>(serde_json::json!({spelling: 4.5})).is_err(),
            "{spelling}"
        );
    }
}

#[test]
fn opacity_mode_defaults_to_background_and_serializes_lowercase() {
    let default = TerminalConfig::default();
    assert_eq!(default.opacity_mode, None);
    assert_eq!(default.opacity_mode_or_default(), OpacityMode::Background);
    assert_eq!(OpacityMode::default(), OpacityMode::Background);
    assert_eq!(default.opacity, None);
    assert_eq!(default.opacity_value(), 1.0);
    for text in ["{}", r#"{"opacity_mode":null}"#] {
        let config = serde_json::from_str::<TerminalConfig>(text).unwrap();
        assert_eq!(config.opacity_mode, None);
        assert!(
            serde_json::to_value(&config).unwrap()["opacity_mode"].is_null(),
            "omission stays unset"
        );
    }
    for (mode, spelling) in [
        (OpacityMode::Background, "background"),
        (OpacityMode::Everything, "everything"),
    ] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({"opacity_mode": spelling, "opacity": 0.5}))
                .unwrap();
        assert_eq!(config.opacity_mode, Some(mode));
        assert_eq!(config.opacity_mode_or_default(), mode);
        assert_eq!(config.opacity_value(), 0.5);
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["opacity_mode"], spelling);
        assert_eq!(
            serde_json::from_value::<TerminalConfig>(value).unwrap(),
            config
        );
    }
    // KDL matches case-insensitively and stores lowercase; the model itself
    // accepts only the canonical spelling.
    for value in [
        serde_json::json!("Everything"),
        serde_json::json!("Background"),
        serde_json::json!("sideways"),
        serde_json::json!(true),
        serde_json::json!(1),
    ] {
        assert!(
            serde_json::from_value::<TerminalConfig>(serde_json::json!({"opacity_mode": value}))
                .is_err(),
            "{value}"
        );
    }
}

#[test]
fn remote_transport_defaults_to_ssh_and_is_omitted_when_unset() {
    let unset = TerminalConfig::default();
    assert_eq!(unset.remote_transport, None);
    assert_eq!(unset.remote_transport_or_default(), RemoteTransport::Ssh);
    // An image that predates the setting refuses the key, so an unset one is not written.
    let value = serde_json::to_value(&unset).unwrap();
    assert!(value.get("remote_transport").is_none());
    assert_eq!(
        serde_json::from_value::<TerminalConfig>(value).unwrap(),
        unset
    );
    for (name, transport) in [
        ("ssh", RemoteTransport::Ssh),
        ("quic", RemoteTransport::Quic),
    ] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({"remote_transport": name})).unwrap();
        assert_eq!(config.remote_transport, Some(transport));
        assert_eq!(config.remote_transport_or_default(), transport);
        assert_eq!(
            serde_json::to_value(&config).unwrap()["remote_transport"],
            name
        );
    }
    for bad in ["SSH", "tcp", ""] {
        assert!(
            serde_json::from_value::<TerminalConfig>(serde_json::json!({"remote_transport": bad}))
                .is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn predictive_echo_defaults_to_off_and_is_omitted_when_unset() {
    let unset = TerminalConfig::default();
    assert_eq!(unset.predictive_echo, None);
    assert!(!unset.predictive_echo_enabled());
    // An image that predates the setting refuses the key, so an unset one is not written.
    let value = serde_json::to_value(&unset).unwrap();
    assert!(value.get("predictive_echo").is_none());
    assert_eq!(
        serde_json::from_value::<TerminalConfig>(value).unwrap(),
        unset
    );
    for enabled in [false, true] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({"predictive_echo": enabled})).unwrap();
        assert_eq!(config.predictive_echo, Some(enabled));
        assert_eq!(config.predictive_echo_enabled(), enabled);
        assert_eq!(
            serde_json::to_value(&config).unwrap()["predictive_echo"],
            enabled
        );
    }
    for bad in ["1", "0", "\"true\"", "[]", "{}"] {
        assert!(
            serde_json::from_str::<TerminalConfig>(&format!("{{\"predictive_echo\":{bad}}}"))
                .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn button_settings_are_left_out_when_unset() {
    let unset = serde_json::to_value(TerminalConfig::default()).unwrap();
    for name in [
        "button_pressed_depth",
        "button_edge",
        "button_font",
        "button_font_weight",
        "button_font_italic",
        "button_font_size",
        "title_font",
        "title_font_weight",
        "title_font_italic",
        "title_font_size",
    ] {
        assert!(unset.get(name).is_none(), "{name}");
    }
    // Images from before pixel depths read and write a boolean.
    for (value, depth) in [
        (serde_json::json!(true), ButtonDepth::Lines(true)),
        (serde_json::json!(false), ButtonDepth::Lines(false)),
        (serde_json::json!(-3), ButtonDepth::Pixels(-3)),
    ] {
        let config: TerminalConfig =
            serde_json::from_value(serde_json::json!({ "button_depth": value })).unwrap();
        assert_eq!(config.button_depth, Some(depth));
        assert_eq!(
            serde_json::to_value(&config).unwrap()["button_depth"],
            value
        );
    }
}

#[test]
fn quic_keep_alive_omits_unset_and_validates_serialized_values() {
    let unset = TerminalConfig::default();
    assert_eq!(unset.quic_keep_alive_ms.unwrap_or_default().millis(), 5000);
    assert!(serde_json::to_value(unset)
        .unwrap()
        .get("quic_keep_alive_ms")
        .is_none());
    for ms in [499, 500, 5000, 30000, 30001] {
        let config =
            serde_json::from_value::<TerminalConfig>(serde_json::json!({"quic_keep_alive_ms": ms}));
        if (500..=30000).contains(&ms) {
            assert_eq!(
                serde_json::to_value(config.unwrap()).unwrap()["quic_keep_alive_ms"],
                ms
            );
        } else {
            assert!(config.is_err());
        }
    }
}
