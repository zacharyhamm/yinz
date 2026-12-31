use super::*;

fn fixture() -> NativeResume {
    serde_json::from_str(include_str!(
        "../../../src/unit/fixtures/client-resume-native-v3.json"
    ))
    .map(|envelope: serde_json::Value| serde_json::from_value(envelope["state"].clone()).unwrap())
    .unwrap()
}

#[test]
fn native_resume_validates_the_complete_cli_fixture_and_dpi_state() {
    let mut state = fixture();
    state.validate().unwrap();
    assert_eq!(state.target.name.as_ref().unwrap().as_str(), "active");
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
fn native_resume_keeps_button_settings_and_leaves_them_out_when_unset() {
    let mut state = fixture();
    let bytes = serde_json::to_string(&state).unwrap();
    for name in [
        "button_font",
        "button_pressed",
        "button_edge",
        "title_font",
        "\"buttons\"",
        "titles",
    ] {
        assert!(!bytes.contains(name), "{name}");
    }

    state.settings.font_size = Some(11.0);
    state.settings.button_font = Some("Inter".into());
    state.settings.button_font_size = Some(9.7);
    state.settings.title_font_italic = Some(true);
    state.fonts = window::effective_font_options(&state.settings, state.zoom, state.scale);
    assert!(state.fonts.buttons.is_some() && state.fonts.titles.is_some());
    state.validate().unwrap();
    let bytes = serde_json::to_string(&state).unwrap();
    let mut read: NativeResume = serde_json::from_str(&bytes).unwrap();
    read.validate().unwrap();
    assert_eq!(read.fonts, state.fonts);
    read.settings.title_font_italic = None;
    assert!(
        read.validate().is_err(),
        "the fonts are not those settings'"
    );
}

#[test]
fn native_resume_requires_a_grant_correlated_with_its_operation() {
    let state = fixture();
    state.validate().unwrap();
    // The verbatim server string is kept; only its parsed value must match.
    let mut upper = fixture();
    upper.grant.as_mut().unwrap().operation = upper.operation.to_string().to_uppercase();
    upper.validate().unwrap();
    let cases: [fn(&mut NativeResume); 6] = [
        |state| state.grant.as_mut().unwrap().revision += 1,
        |state| state.grant.as_mut().unwrap().operation = uuid::Uuid::new_v4().to_string(),
        |state| state.grant.as_mut().unwrap().operation = "not-a-uuid".into(),
        |state| {
            let other = ClientId::new(state.source_client.get() + 1);
            state.grant.as_mut().unwrap().source_client = other
        },
        |state| state.grant.as_mut().unwrap().claim.generation = 0,
        |state| state.grant.as_mut().unwrap().claim.attempt = uuid::Uuid::nil(),
    ];
    for broken in cases {
        let mut state = fixture();
        broken(&mut state);
        assert!(state.validate().is_err());
    }
    // A grantless state is a bound v4 state only (#257): #256's v3 decode and write refuse it.
    let mut missing = serde_json::to_value(fixture()).unwrap();
    missing.as_object_mut().unwrap().remove("grant");
    let grantless = serde_json::from_value::<NativeResume>(missing).unwrap();
    grantless.validate().unwrap();
    assert!(grantless.grant.is_none());
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = yinz_runtime::RuntimePaths::resolve(&yinz_runtime::paths::PathInputs::for_root(
        root.path(),
    ))
    .unwrap();
    assert!(
        grantless.write(&paths).is_err(),
        "a v3 record requires its grant"
    );
}

#[test]
fn native_resume_v2_fixture_is_historical() {
    use std::sync::Arc;
    use yinz_runtime::{paths::PathInputs, RuntimePaths};
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let paths = Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let record = yinz_client::update::resume::NativeRecord::create(&paths).unwrap();
    let path = record.path();
    let bytes = include_bytes!("../../../src/unit/fixtures/client-resume-native-v2.json");
    std::fs::write(&path, bytes).unwrap();
    let error = yinz_client::update::resume::dispatch_resume(paths, &path, |_, _| {
        panic!("a historical record reached the reopen entry")
    })
    .unwrap_err();
    assert!(
        error.to_string().contains("historical native resume v2"),
        "{error:#}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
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
fn native_resume_rejects_side_effecting_launch_fields() {
    let state = fixture();
    let mut serialized = serde_json::to_value(&state).unwrap();
    serialized["duration_secs"] = 15.into();
    assert!(serde_json::from_value::<NativeResume>(serialized).is_err());

    let mut serialized = serde_json::to_value(&state).unwrap();
    serialized["record"] = "/tmp/sentinel".into();
    assert!(serde_json::from_value::<NativeResume>(serialized).is_err());
}

#[test]
fn native_capture_optional_selection_retries_only_for_serialized_size() {
    use yinz_client::update::resume::{NativeRecord, MAX_RESUME_BYTES};
    use yinz_runtime::{paths::PathInputs, RuntimePaths};
    let root = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap();
    let mut state = fixture();
    state.clipboard.primary = ClipboardText::Unsupported;
    state.clipboard.regular = ClipboardText::Text(String::new());
    let mut probe = NativeRecord::create(&paths).unwrap();
    probe.write(&state).unwrap();
    let overhead = probe.path().metadata().unwrap().len() as usize;
    state.clipboard.regular = ClipboardText::Text("x".repeat(MAX_RESUME_BYTES - overhead));
    state.selection = Some(
        serde_json::from_value(serde_json::json!({
            "source":{"pane":0,"terminal":1,"supervisor":b"012345abcdef"},
            "pattern":["x","y"], "before":0, "selected":2,"reverse":false
        }))
        .unwrap(),
    );
    let mut calls = 0;
    let error = state
        .write_with(|_| {
            calls += 1;
            Err(std::io::Error::other("storage unavailable").into())
        })
        .unwrap_err();
    assert_eq!(calls, 1);
    assert_eq!(error.to_string(), "storage unavailable");
    assert!(state.selection.is_some());
    let record = state.write(&paths).unwrap();
    assert_eq!(
        record.path().metadata().unwrap().len(),
        MAX_RESUME_BYTES as u64
    );
    yinz_client::update::resume::dispatch_resume(std::sync::Arc::new(paths),&record.path(),|_,claim|{
        let decoded = NativeResume::decode(&claim)?;
        assert!(decoded.selection.is_none());
        assert!(matches!(decoded.clipboard.primary,ClipboardText::Unsupported));
        assert!(matches!(decoded.clipboard.regular,ClipboardText::Text(text) if text.len()==MAX_RESUME_BYTES-overhead));
        Ok(0)
    }).unwrap();
}

fn decoded_after_write(state: NativeResume) -> serde_json::Value {
    use yinz_runtime::{paths::PathInputs, RuntimePaths};
    let root = tempfile::tempdir().unwrap();
    let paths =
        std::sync::Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let record = state.write(&paths).unwrap();
    let mut decoded = None;
    yinz_client::update::resume::dispatch_resume(paths, &record.path(), |_, claim| {
        decoded = Some(serde_json::to_value(NativeResume::decode(&claim)?).unwrap());
        Ok(0)
    })
    .unwrap();
    decoded.unwrap()
}

#[test]
fn native_resume_degrades_primary_then_regular_to_fit_the_record() {
    let mega = 1 << 20;
    // Each selection fits on its own; together they exceed the record.
    let mut state = fixture();
    state.clipboard.regular = ClipboardText::Text("r".repeat(3 * mega));
    state.clipboard.primary = ClipboardText::Text("p".repeat(3 * mega));
    let decoded = decoded_after_write(state);
    assert_eq!(
        decoded["clipboard"]["regular"]["text"]
            .as_str()
            .unwrap()
            .len(),
        3 * mega
    );
    assert_eq!(decoded["clipboard"]["primary"], "indeterminate");

    // Escaping doubles a newline, so this regular text alone exceeds the record.
    let mut state = fixture();
    state.clipboard.regular = ClipboardText::Text("\n".repeat(3 * mega));
    state.clipboard.primary = ClipboardText::Unsupported;
    let decoded = decoded_after_write(state);
    assert_eq!(decoded["clipboard"]["regular"], "indeterminate");
    assert_eq!(decoded["clipboard"]["primary"], "unsupported");

    // Only a selection that overflows the record by itself is shed; small text stays.
    let newlines = || ClipboardText::Text("\n".repeat(3 * mega));
    let small = |text: &str| ClipboardText::Text(text.into());
    let shed = serde_json::json!("indeterminate");
    for (regular, primary, expected) in [
        (
            newlines(),
            small("p"),
            [shed.clone(), serde_json::json!({"text": "p"})],
        ),
        (
            small("r"),
            newlines(),
            [serde_json::json!({"text": "r"}), shed.clone()],
        ),
        (newlines(), newlines(), [shed.clone(), shed.clone()]),
    ] {
        let mut state = fixture();
        state.clipboard.regular = regular;
        state.clipboard.primary = primary;
        let decoded = decoded_after_write(state);
        assert_eq!(
            [
                &decoded["clipboard"]["regular"],
                &decoded["clipboard"]["primary"]
            ],
            [&expected[0], &expected[1]]
        );
    }
}

#[test]
fn native_resume_records_an_oversized_reader_marker_as_indeterminate() {
    use crate::input::clipboard::ClipboardRead;
    let mut state = fixture();
    ClipboardRead::Complete(ClipboardState {
        memory: false,
        regular: ClipboardText::TooLarge,
        primary: ClipboardText::Text("kept".into()),
    })
    .apply(&mut state.clipboard);
    let decoded = decoded_after_write(state);
    assert_eq!(decoded["clipboard"]["regular"], "indeterminate");
    assert_eq!(decoded["clipboard"]["primary"]["text"], "kept");
}

#[test]
fn native_resume_memory_clipboard_beyond_the_limit_still_records() {
    use crate::input::clipboard::{Clipboard, ClipboardRead};
    use yinz_client::update::resume::MAX_RESUME_BYTES;
    let mut clipboard = Clipboard::in_memory();
    clipboard.set(&"x".repeat(MAX_RESUME_BYTES + 1));
    clipboard.set_primary(&"y".repeat(MAX_RESUME_BYTES));
    let read = clipboard.snapshot().unwrap();
    let mut state = fixture();
    read(std::time::Instant::now(), &mut |value: ClipboardRead| {
        value.apply(&mut state.clipboard)
    });
    assert!(state.clipboard.memory);
    assert!(matches!(
        state.clipboard.regular,
        ClipboardText::Indeterminate
    ));
    assert!(
        matches!(&state.clipboard.primary, ClipboardText::Text(text) if text.len() == MAX_RESUME_BYTES)
    );
    // The primary text fits alone but not with the rest of the record.
    let decoded = decoded_after_write(state);
    assert_eq!(decoded["clipboard"]["memory"], true);
    assert_eq!(decoded["clipboard"]["regular"], "indeterminate");
    assert_eq!(decoded["clipboard"]["primary"], "indeterminate");
}

fn bound_input(
    root: &std::path::Path,
    operation: uuid::Uuid,
    source_client: ClientId,
) -> (
    yinz_client::update::resume::BoundRecord,
    yinz_client::update::resume::NativeInput,
) {
    use yinz_client::update::resume::{
        open_input, BoundRecord, Direction, ExecutableIdentity, Executables,
    };
    let running = ExecutableIdentity::current().unwrap();
    let state = serde_json::to_value(fixture()).unwrap();
    let mut record = BoundRecord::create_in(
        root,
        operation,
        source_client,
        Executables {
            forward: running,
            rollback: running,
        },
        &state,
    )
    .unwrap();
    let grant = yinz_types::update_client::NativeClaim {
        attempt: uuid::Uuid::from_u128(1),
        generation: 1,
        destination: yinz_types::session_update::ServerIdentity {
            server_pid: 1,
            server_instance: "test".into(),
        },
    };
    let ticket = record.authorize(Direction::Rollback, &grant).unwrap();
    let input = open_input(&record.path(), &ticket).unwrap();
    (record, input)
}

fn record_entries(record: &yinz_client::update::resume::BoundRecord) -> Vec<(String, Vec<u8>)> {
    let mut entries: Vec<_> = std::fs::read_dir(record.path().parent().unwrap())
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                std::fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    entries.sort();
    entries
}

#[test]
fn native_input_bound_record_from_the_cli_fixture_decodes_and_validates() {
    let root = tempfile::tempdir().unwrap();
    let expected = fixture();
    let (_record, input) = bound_input(root.path(), expected.operation, expected.source_client);
    let decoded = NativeResume::decode_bound(&input).unwrap();
    assert!(serde_json::to_value(&decoded).unwrap() == serde_json::to_value(&expected).unwrap());
}

#[test]
fn native_input_bound_state_must_name_the_binding_operation_and_client() {
    let expected = fixture();
    for (operation, client) in [
        (uuid::Uuid::from_u128(9), expected.source_client),
        (
            expected.operation,
            ClientId::new(expected.source_client.get() + 1),
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (record, input) = bound_input(root.path(), operation, client);
        let before = record_entries(&record);
        let error = NativeResume::decode_bound(&input).err().unwrap();
        assert!(error
            .to_string()
            .contains("another operation or original client"));
        assert_eq!(record_entries(&record), before);
    }
}

/// The production callback admits bound inputs (#257), but refuses an invalid state before it
/// opens a window, probes a session or consumes anything.
#[test]
fn native_input_production_admission_refuses_invalid_state_and_leaves_every_entry() {
    use yinz_runtime::{paths::PathInputs, RuntimePaths};
    let root = tempfile::tempdir().unwrap();
    let paths =
        std::sync::Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let expected = fixture();
    let records = tempfile::tempdir().unwrap();
    // The binding names another operation than the state does.
    let (record, input) = bound_input(
        records.path(),
        uuid::Uuid::from_u128(77),
        expected.source_client,
    );
    let before = record_entries(&record);
    assert_eq!(before.len(), 3, "original, backup and attempt entry");
    let error = crate::admit_native_input(paths.clone(), input).unwrap_err();
    assert!(error
        .to_string()
        .contains("another operation or original client"));
    assert_eq!(record_entries(&record), before);
    let name = expected.target.name.unwrap();
    assert!(
        !paths.socket_path(&name).unwrap().exists(),
        "admission never creates a session"
    );
}

/// The leased bound state (#333): a separate fixture, so v2 and v3 stay historical.
fn leased() -> NativeResume {
    serde_json::from_str(include_str!(
        "../../../src/unit/fixtures/client-resume-native-leased-state.json"
    ))
    .unwrap()
}

#[test]
fn native_resume_leased_fixture_validates_only_with_desktop_clipboard_state() {
    let state = leased();
    #[cfg(target_os = "linux")]
    {
        state.validate().unwrap();
        let lease = state.clipboard_lease.as_ref().unwrap();
        assert_eq!(lease.operation, state.operation);
        // The lease never travels with in-memory clipboard state.
        let mut memory = leased();
        memory.clipboard.memory = true;
        assert!(memory.validate().is_err());
        let mut elsewhere = leased();
        elsewhere.clipboard_lease.as_mut().unwrap().operation = uuid::Uuid::from_u128(9);
        assert!(elsewhere.validate().is_err());
        let mut nonce = leased();
        nonce.clipboard_lease.as_mut().unwrap().nonce = "short".into();
        assert!(nonce.validate().is_err());
        let mut relative = leased();
        relative.clipboard_lease.as_mut().unwrap().endpoint = ".yl-x/l".into();
        assert!(relative.validate().is_err());
    }
    #[cfg(not(target_os = "linux"))]
    assert!(state.validate().is_err());
    // Without a lease the state carries no field for it, as before #333.
    let unleased = serde_json::to_value(fixture()).unwrap();
    assert!(unleased.get("clipboard_lease").is_none());
}

/// Only #361's bound path accepts a lease; the unleased v3 path refuses it before #256's
/// reopen could seed anything from it.
#[test]
fn native_resume_lease_is_accepted_only_on_the_bound_path() {
    use yinz_runtime::{paths::PathInputs, RuntimePaths};
    let root = tempfile::tempdir().unwrap();
    let state = leased();
    let (record, input) = {
        use yinz_client::update::resume::{
            open_input, BoundRecord, Direction, ExecutableIdentity, Executables,
        };
        let running = ExecutableIdentity::current().unwrap();
        let mut record = BoundRecord::create_in(
            root.path(),
            state.operation,
            state.source_client,
            Executables {
                forward: running,
                rollback: running,
            },
            &serde_json::to_value(&state).unwrap(),
        )
        .unwrap();
        let grant = yinz_types::update_client::NativeClaim {
            attempt: uuid::Uuid::from_u128(1),
            generation: 1,
            destination: yinz_types::session_update::ServerIdentity {
                server_pid: 1,
                server_instance: "test".into(),
            },
        };
        let ticket = record.authorize(Direction::Forward, &grant).unwrap();
        let input = open_input(&record.path(), &ticket).unwrap();
        (record, input)
    };
    #[cfg(target_os = "linux")]
    assert_eq!(
        NativeResume::decode_bound(&input).unwrap().clipboard_lease,
        state.clipboard_lease
    );
    drop((input, record));

    let paths =
        std::sync::Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let mut v3 = yinz_client::update::resume::NativeRecord::create(&paths).unwrap();
    v3.write(&serde_json::to_value(&state).unwrap()).unwrap();
    let mut refused = None;
    let _ = yinz_client::update::resume::dispatch_resume(paths, &v3.path(), |_, claim| {
        refused = Some(NativeResume::decode(&claim).is_err());
        Ok(0)
    });
    assert_eq!(refused, Some(true));
}

/// The bound writer sheds an oversized desktop observation to Indeterminate on the same
/// ladder as the v3 writer, so an observation never vetoes a publisher lease.
#[cfg(target_os = "linux")]
#[test]
fn native_resume_bound_writer_sheds_an_oversized_observation() {
    use yinz_client::update::resume::{open_input, Direction, ExecutableIdentity, Executables};
    let root = tempfile::tempdir().unwrap();
    let mut state = leased();
    state.clipboard.regular = ClipboardText::Text("\n".repeat(3 << 20));
    state.clipboard.primary = ClipboardText::Text("kept".into());
    let running = ExecutableIdentity::current().unwrap();
    let lease = state.clipboard_lease.clone();
    let mut record = state
        .write_bound_in(
            root.path(),
            Executables {
                forward: running,
                rollback: running,
            },
        )
        .unwrap();
    let grant = yinz_types::update_client::NativeClaim {
        attempt: uuid::Uuid::from_u128(1),
        generation: 1,
        destination: yinz_types::session_update::ServerIdentity {
            server_pid: 1,
            server_instance: "test".into(),
        },
    };
    let ticket = record.authorize(Direction::Forward, &grant).unwrap();
    let input = open_input(&record.path(), &ticket).unwrap();
    let decoded = NativeResume::decode_bound(&input).unwrap();
    assert!(matches!(
        decoded.clipboard.regular,
        ClipboardText::Indeterminate
    ));
    assert!(matches!(&decoded.clipboard.primary, ClipboardText::Text(text) if text == "kept"));
    assert_eq!(decoded.clipboard_lease, lease);
}

/// A remote window's record (#260): the host and remote settings its successor reattaches with, validated as the launcher validates them, and admitted only on the bound path.
fn remote() -> NativeResume {
    let mut state = fixture();
    state.remote = Some(crate::resume::RemoteResumeTarget::new(
        "box.example".into(),
        crate::remote::RemoteSettings {
            env: yinz_types::envs::EnvironmentVariables::from_data(
                [("SSH_AUTH_SOCK".into(), "/agent.sock".into())].into(),
            ),
            ..Default::default()
        },
    ));
    state
}

#[test]
fn native_resume_keeps_and_validates_remote_background_images() {
    let mut state = remote();
    state.settings.remote_background_images =
        Some([("box.example".into(), "~/Pictures/box.png".into())].into());
    let encoded = serde_json::to_string(&state).unwrap();
    let mut decoded: NativeResume = serde_json::from_str(&encoded).unwrap();
    decoded.validate().unwrap();
    let host = decoded.remote.as_ref().map(|remote| remote.host.as_str());
    assert_eq!(
        decoded.settings.background_image_for(host),
        Some("~/Pictures/box.png")
    );
    decoded.settings.remote_background_images =
        Some([("invalid host".into(), "/ignored.jpg".into())].into());
    assert!(decoded.validate().is_err());
}

#[test]
fn native_resume_remote_target_validates_its_host_name_and_revision() {
    let state = remote();
    state.validate().unwrap();
    let value = serde_json::to_value(&state).unwrap();
    assert_eq!(value["remote"]["revision"], 1);
    assert_eq!(value["remote"]["host"], "box.example");
    let decoded: NativeResume = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        decoded.remote.unwrap().env,
        remote().remote.unwrap().env,
        "the SSH environment survives the record verbatim"
    );
    // A local record does not carry the field, so older successors read it unchanged.
    assert!(serde_json::to_value(fixture())
        .unwrap()
        .get("remote")
        .is_none());

    let mut newer = remote();
    newer.remote.as_mut().unwrap().revision = 2;
    assert!(newer.validate().is_err());
    let mut option = remote();
    option.remote.as_mut().unwrap().host = "-oProxyCommand=evil".into();
    let error = option.validate().unwrap_err();
    assert!(format!("{error:#}").contains("invalid native resume SSH host"));
    let mut name = remote();
    name.target.name = Some("../escape".into());
    let error = name.validate().unwrap_err();
    assert!(format!("{error:#}").contains("invalid native resume session name"));

    // Unknown fields in the target are refused, not ignored.
    let mut extra = serde_json::to_value(remote()).unwrap();
    extra["remote"]["port"] = 22.into();
    assert!(serde_json::from_value::<NativeResume>(extra).is_err());
}

/// The captured transport survives the record. ssh is left out of the target, so a window that
/// never set the key writes a record an image without the setting accepts, and that image's
/// target decodes as ssh. An explicit value stays in `settings`, which such an image refuses.
#[test]
fn native_resume_remote_transport_is_recorded_and_defaults_to_ssh() {
    use yinz_types::input::native_terminal::RemoteTransport;
    let decode = |value: &serde_json::Value| serde_json::from_value::<NativeResume>(value.clone());

    let unset = serde_json::to_value(remote()).unwrap();
    let mut keys: Vec<_> = unset["remote"].as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(keys, ["env", "host", "revision"]);
    assert!(unset["settings"].get("remote_transport").is_none());
    let decoded = decode(&unset).unwrap();
    assert_eq!(decoded.remote.unwrap().transport, RemoteTransport::Ssh);

    let mut quic = remote();
    quic.remote.as_mut().unwrap().transport = RemoteTransport::Quic;
    let mut value = serde_json::to_value(&quic).unwrap();
    assert_eq!(value["remote"]["transport"], "quic");
    assert_eq!(value["remote"]["revision"], 1);
    let decoded = decode(&value).unwrap();
    decoded.validate().unwrap();
    assert_eq!(decoded.remote.unwrap().transport, RemoteTransport::Quic);
    assert!(value["remote"].get("quic_keep_alive_ms").is_none());
    assert_eq!(
        decode(&value)
            .unwrap()
            .remote
            .unwrap()
            .quic_keep_alive_ms
            .millis(),
        5000
    );
    quic.remote.as_mut().unwrap().quic_keep_alive_ms = "1500".parse().unwrap();
    let mut custom = serde_json::to_value(&quic).unwrap();
    assert_eq!(
        decode(&custom)
            .unwrap()
            .remote
            .unwrap()
            .quic_keep_alive_ms
            .millis(),
        1500
    );
    custom["remote"]["quic_keep_alive_ms"] = 0.into();
    assert!(decode(&custom).is_err());
    value["remote"]["transport"] = "tcp".into();
    assert!(decode(&value).is_err());

    let mut explicit = remote();
    explicit.settings.remote_transport = Some(RemoteTransport::Ssh);
    let value = serde_json::to_value(&explicit).unwrap();
    assert_eq!(value["settings"]["remote_transport"], "ssh");
    assert!(value["remote"].get("transport").is_none());
}

/// Unset, the setting leaves the record as an image without it writes and accepts it.
#[test]
fn native_resume_predictive_echo_is_recorded_only_when_set() {
    let unset = serde_json::to_value(remote()).unwrap();
    assert!(unset["settings"].get("predictive_echo").is_none());
    for enabled in [false, true] {
        let mut explicit = remote();
        explicit.settings.predictive_echo = Some(enabled);
        let value = serde_json::to_value(&explicit).unwrap();
        assert_eq!(value["settings"]["predictive_echo"], enabled);
        let decoded = serde_json::from_value::<NativeResume>(value).unwrap();
        decoded.validate().unwrap();
        assert_eq!(decoded.settings.predictive_echo, Some(enabled));
    }
}

#[test]
fn native_resume_remote_target_is_refused_on_the_unleased_path() {
    use yinz_runtime::{paths::PathInputs, RuntimePaths};
    let root = tempfile::tempdir().unwrap();
    let paths =
        std::sync::Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let state = remote();
    let mut v3 = yinz_client::update::resume::NativeRecord::create(&paths).unwrap();
    v3.write(&serde_json::to_value(&state).unwrap()).unwrap();
    let mut refused = None;
    let _ = yinz_client::update::resume::dispatch_resume(paths.clone(), &v3.path(), |_, claim| {
        refused = Some(format!("{:#}", NativeResume::decode(&claim).err().unwrap()));
        Ok(0)
    });
    assert!(
        refused
            .as_deref()
            .is_some_and(|error| error.contains("names a remote target")),
        "{refused:?}"
    );
}

/// The entry without the launcher's hooks cannot reach the host: it refuses before it probes
/// or connects to anything, and keeps the record.
#[cfg(feature = "attachment-test-support")]
#[test]
fn native_resume_remote_record_without_launcher_hooks_is_refused_before_any_probe() {
    use yinz_runtime::{paths::PathInputs, RuntimePaths};
    let root = tempfile::tempdir().unwrap();
    let paths =
        std::sync::Arc::new(RuntimePaths::resolve(&PathInputs::for_root(root.path())).unwrap());
    let state = remote();
    let records = tempfile::tempdir().unwrap();
    let (record, input) = {
        use yinz_client::update::resume::{
            open_input, BoundRecord, Direction, ExecutableIdentity, Executables,
        };
        let running = ExecutableIdentity::current().unwrap();
        let mut record = BoundRecord::create_in(
            records.path(),
            state.operation,
            state.source_client,
            Executables {
                forward: running,
                rollback: running,
            },
            &serde_json::to_value(&state).unwrap(),
        )
        .unwrap();
        let grant = yinz_types::update_client::NativeClaim {
            attempt: uuid::Uuid::from_u128(1),
            generation: 1,
            destination: yinz_types::session_update::ServerIdentity {
                server_pid: 1,
                server_instance: "test".into(),
            },
        };
        let ticket = record.authorize(Direction::Forward, &grant).unwrap();
        (record.path(), open_input(&record.path(), &ticket).unwrap())
    };
    let decoded = NativeResume::decode_bound(&input).unwrap();
    assert_eq!(decoded.remote.as_ref().unwrap().host, "box.example");
    let error = crate::restart_fixture::admit_surface_free(paths.clone(), input).unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("is on box.example, which this entry cannot reach")
            && error.contains("Reattach with `yinz terminal --remote box.example -- active`."),
        "{error}"
    );
    assert!(record.exists());
    let name = state.target.name.unwrap();
    assert!(!paths.socket_path(&name).unwrap().exists());
}
