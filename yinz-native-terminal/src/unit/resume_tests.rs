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
fn native_resume_round_trips_a_typed_private_record_at_the_byte_limit() {
    use std::{fs::OpenOptions, io::Write, sync::Arc};
    use yinz_client::update::resume::{dispatch_resume, NativeRecord, MAX_RESUME_BYTES};
    use yinz_runtime::{paths::PathInputs, RuntimePaths};

    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let mut state = fixture();
    let mut record = NativeRecord::create(&paths).unwrap();
    let path = record.path();
    state.clipboard.regular = ClipboardText::Text(String::new());
    record.write(&state).unwrap();
    let overhead = path.metadata().unwrap().len() as usize;
    let text_bytes = MAX_RESUME_BYTES - overhead;
    // A newline uses two serialized bytes and one clipboard byte.
    let mut text = "\n".repeat(text_bytes / 2);
    text.push_str(&"x".repeat(text_bytes % 2));
    state.clipboard.regular = ClipboardText::Text(text);
    state.validate().unwrap();
    record.write(&state).unwrap();
    assert_eq!(path.metadata().unwrap().len(), MAX_RESUME_BYTES as u64);

    let error = dispatch_resume(Arc::clone(&paths), &path, |_, claim| {
        let restored: NativeResume = claim.decode().unwrap();
        restored.validate().unwrap();
        assert!(serde_json::to_value(&restored).unwrap() == serde_json::to_value(&state).unwrap());
        anyhow::bail!("fixture refused launch after decoding");
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "fixture refused launch after decoding");
    assert!(path.is_file());

    // Trailing JSON whitespace makes the same typed state one byte too large on read.
    OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b" ")
        .unwrap();
    let error = dispatch_resume(paths, &path, |_, _| {
        panic!("oversized record reached launch")
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "update file exceeded its limit");
    assert!(path.is_file());

    let ClipboardText::Text(text) = &mut state.clipboard.regular else {
        panic!("fixture lost its regular clipboard text");
    };
    text.push('x');
    let error = record.write(&state).unwrap_err();
    assert!(format!("{error:#}").contains("4 MiB"));
    drop(record);
    assert!(!path.exists());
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
