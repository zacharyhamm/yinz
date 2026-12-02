use super::*;

fn fixture() -> NativeResume {
    serde_json::from_str(include_str!(
        "../../../src/unit/fixtures/client-resume-native-v1.json"
    ))
    .map(|envelope: serde_json::Value| serde_json::from_value(envelope["state"].clone()).unwrap())
    .unwrap()
}

#[test]
fn native_resume_validates_the_complete_cli_fixture_and_dpi_state() {
    let mut state = fixture();
    state.validate().unwrap();
    assert_eq!(state.fonts_at_scale(state.scale), state.fonts);
    assert_eq!(
        state.fonts_at_scale(2.0),
        window::effective_font_options(&state.settings, state.zoom, 2.0)
    );
    assert!(state.fonts_at_scale(2.0).size > state.fonts.size);
    assert_eq!(state.window.mode(), StartupMode::Fullscreen);
    assert_eq!(state.window.starting_bounds().inner, [1024, 768]);
    assert_eq!(state.source_client.get(), 8);
    assert_eq!(state.target.name.as_ref().unwrap().as_str(), "migrated");
    assert_eq!(
        state.reload.opts(&state.installation).data_dir,
        Some(PathBuf::from("/custom/data"))
    );

    state.target.cwd = Some("/tmp".into());
    assert!(state.validate().is_err());
    state.target.cwd = None;
    state.scale = f64::NAN;
    assert!(state.validate().is_err());
    state.scale = 1.25;
    state.fonts.size *= 2.0;
    assert!(state.validate().is_err());
}

#[test]
fn native_resume_only_records_valid_normal_observations() {
    let state = fixture();
    let candidate = state.window.current;
    let mut normal = state.window.normal;
    sample_normal(
        &mut normal,
        Some(candidate.clone()),
        false,
        Some(false),
        true,
    );
    sample_normal(&mut normal, Some(candidate.clone()), true, Some(true), true);
    sample_normal(&mut normal, Some(candidate.clone()), true, None, false);
    sample_normal(&mut normal, None, true, Some(false), true);
    assert_eq!(normal.as_ref().unwrap().inner, [1024, 768]);
    sample_normal(&mut normal, Some(candidate), true, None, true);
    assert_eq!(normal.unwrap().inner, [1920, 1080]);
}

#[test]
fn native_resume_memory_clipboard_restores_regular_and_primary_independently() {
    let state = fixture();
    let mut clipboard = crate::input::clipboard::Clipboard::restore(&state.clipboard);
    assert_eq!(clipboard.get().as_deref(), Some("regular 🦀\nclipboard"));
    assert_eq!(clipboard.get_primary().as_deref(), Some("primary"));
    clipboard.set("new regular");
    assert_eq!(clipboard.get_primary().as_deref(), Some("primary"));
}

#[test]
fn native_resume_rejects_side_effecting_launch_fields() {
    let state = fixture();
    let mut serialized = serde_json::to_value(&state).unwrap();
    serialized["reload"]["duration_secs"] = 15.into();
    assert!(serde_json::from_value::<NativeResume>(serialized).is_err());

    let mut serialized = serde_json::to_value(&state).unwrap();
    serialized["record"] = "/tmp/sentinel".into();
    assert!(serde_json::from_value::<NativeResume>(serialized).is_err());
}
