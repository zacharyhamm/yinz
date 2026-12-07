use super::*;

#[test]
fn resume_decodes_legacy_fixture_without_a_discriminator() {
    let bytes = include_bytes!("fixtures/client-resume-legacy.json");
    assert!(matches!(kind(bytes).unwrap(), Kind::Ansi));
    let record = Resume::decode(bytes, &yinz_runtime::ConfigSearch::empty()).unwrap();
    assert_eq!(record.operation, "operation-1");
    assert_eq!(record.options, Default::default());
    assert_eq!(
        record.target.pane_id,
        Some(yinz_types::data::PaneId::Terminal(
            yinz_types::internal_ids::TerminalId::new(42)
        ))
    );
    assert_eq!(record.source_client.get(), 7);
    assert_eq!(record.remote_host.as_deref(), Some("user@example"));
    assert_eq!(record.target.name.unwrap().as_str(), "legacy-session");
    assert_eq!(record.target.tab_position.unwrap().get(), 2);
    assert_eq!(
        record.config.options.theme.as_deref(),
        Some("solarized-dark")
    );

    let mut value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
    for bad_kind in [serde_json::Value::Null, "unknown".into(), "native".into()] {
        value["kind"] = bad_kind;
        assert!(kind(&serde_json::to_vec(&value).unwrap()).is_err());
    }
}

#[test]
fn native_resume_claim_rejects_busy_stale_and_rebound_entries() {
    let root = tempfile::tempdir().unwrap();
    let mut record = NativeRecord::create_at(root.path()).unwrap();
    record.write(&"resume").unwrap();
    let path = record.path();
    let waiting = File::open(&path).unwrap();
    let first = NativeClaim::open(&path).unwrap();
    assert!(NativeClaim::open(&path).is_err());
    assert_eq!(first.decode::<String>().unwrap(), "resume");
    drop(first); // Failed launch: release without removing the entry.

    let entry = RecordEntry::open(&path).unwrap();
    let retry = NativeClaim::open(&path).unwrap();
    retry.entry.unlink(&retry.file).unwrap();
    assert!(NativeClaim::lock(entry, waiting).is_err());
    assert!(!path.exists());

    let mut record = NativeRecord::create_at(root.path()).unwrap();
    record.write(&"original").unwrap();
    let path = record.path();
    let claim = NativeClaim::open(&path).unwrap();
    let moved = path.with_file_name("original");
    std::fs::rename(&path, &moved).unwrap();
    std::fs::write(&path, "replacement").unwrap();
    std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    assert!(claim.decode::<String>().is_err());
    drop(record);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "replacement");
    assert!(moved.exists());
}

#[test]
fn native_resume_serialized_byte_limit_is_inclusive_on_read_and_write() {
    let root = tempfile::tempdir().unwrap();
    let mut record = NativeRecord::create_at(root.path()).unwrap();
    let fields = NativeEnvelope {
        kind: "native".into(),
        version: NATIVE_RECORD_VERSION,
        state: "",
    };
    let overhead = serde_json::to_vec(&fields).unwrap().len();
    let exact_len = MAX_RESUME_BYTES - overhead;
    // Each input newline takes two bytes in the actual serialized representation.
    let mut text = "\n".repeat(exact_len / 2);
    text.push_str(&"x".repeat(exact_len % 2));
    record.write(&text).unwrap();
    assert_eq!(
        record.file.metadata().unwrap().len(),
        MAX_RESUME_BYTES as u64
    );
    let path = record.path();
    let claim = NativeClaim::open(&path).unwrap();
    assert_eq!(claim.decode::<String>().unwrap(), text);
    drop(claim);

    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    file.write_all(b" ").unwrap();
    assert!(NativeClaim::open(&path)
        .unwrap()
        .decode::<String>()
        .is_err());
    assert!(path.exists());

    let mut oversized = NativeRecord::create_at(root.path()).unwrap();
    text.push('x');
    assert!(format!("{:#}", oversized.write(&text).unwrap_err()).contains("4 MiB"));
    let path = oversized.path();
    drop(oversized);
    assert!(!path.exists());
}

#[test]
fn native_capture_validates_private_entries_and_descriptor_owner() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let long = root.path().join("a".repeat(120));
    std::fs::create_dir(&long).unwrap();
    let record = NativeRecord::create_at(&long).unwrap();
    let path = record.path();
    assert!(validate_owner(&record.file, geteuid().as_raw().wrapping_add(1)).is_err());
    let wrong = path.with_file_name(".yinz-client-resume-wrong");
    std::fs::rename(&path, &wrong).unwrap();
    assert!(NativeClaim::open(&wrong).is_err());
    symlink(&wrong, &path).unwrap();
    assert!(NativeClaim::open(&path).is_err());
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(&wrong, &path).unwrap();
    std::fs::hard_link(&path, &wrong).unwrap();
    assert!(NativeClaim::open(&path).is_err());
    std::fs::remove_file(&wrong).unwrap();
    for mode in [0o400, 0o644] {
        std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
        assert!(NativeClaim::open(&path).is_err());
    }
    std::fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
    let parent = path.parent().unwrap();
    let link = root.path().join("parent");
    symlink(parent, &link).unwrap();
    assert!(NativeClaim::open(&link.join(path.file_name().unwrap())).is_err());
    std::fs::set_permissions(parent, Permissions::from_mode(0o755)).unwrap();
    assert!(NativeClaim::open(&path).is_err());
    std::fs::set_permissions(parent, Permissions::from_mode(0o700)).unwrap();
    assert!(NativeClaim::open(&path).is_ok());
    std::fs::rename(&path, &wrong).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(NativeClaim::open(&path).is_err());
    assert!(path.is_dir());
    std::fs::remove_dir(&path).unwrap();
    std::fs::rename(&wrong, &path).unwrap();
    assert!(path.exists());
}

#[test]
fn native_capture_refuses_historical_and_malformed_tags() {
    assert!(matches!(
        kind(include_bytes!(
            "../../../src/unit/fixtures/client-resume-native-v1.json"
        ))
        .unwrap(),
        Kind::HistoricalNative(1)
    ));
    assert!(matches!(
        kind(include_bytes!(
            "../../../src/unit/fixtures/client-resume-native-v2.json"
        ))
        .unwrap(),
        Kind::HistoricalNative(2)
    ));
    assert!(matches!(
        kind(include_bytes!(
            "../../../src/unit/fixtures/client-resume-native-v3.json"
        ))
        .unwrap(),
        Kind::Native
    ));
    assert!(matches!(
        kind(br#"{"kind":"native","version":4}"#).unwrap(),
        Kind::Bound
    ));
    for bytes in [
        r#"{"version":2}"#,
        r#"{"kind":"native","version":0}"#,
        r#"{"kind":"native","version":5}"#,
        r#"{"kind":"native"}"#,
        r#"{"kind":"native","version":99}"#,
        r#"{"kind":"native","version":null}"#,
        r#"{"kind":"native","version":"2"}"#,
    ] {
        assert!(kind(bytes.as_bytes()).is_err());
    }
}

#[test]
fn native_resume_consume_removes_the_record_and_its_private_directory() {
    let root = tempfile::tempdir().unwrap();
    let mut record = NativeRecord::create_at(root.path()).unwrap();
    record.write(&"resume").unwrap();
    let path = record.path();
    let directory = path.parent().unwrap().to_owned();
    // The capturing process hands the record off without removing it.
    std::mem::forget(record);
    let claim = NativeClaim::open(&path).unwrap();
    assert_eq!(claim.path(), path);
    claim.consume().unwrap();
    assert!(!path.exists());
    assert!(!directory.exists(), "consume left the record directory");

    // An unexpected entry keeps the directory; only the claimed file is removed.
    let mut record = NativeRecord::create_at(root.path()).unwrap();
    record.write(&"resume").unwrap();
    let path = record.path();
    let directory = path.parent().unwrap().to_owned();
    std::mem::forget(record);
    let claim = NativeClaim::open(&path).unwrap();
    std::fs::write(directory.join("unexpected"), "kept").unwrap();
    claim.consume().unwrap();
    assert!(!path.exists());
    assert_eq!(
        std::fs::read_to_string(directory.join("unexpected")).unwrap(),
        "kept"
    );

    // A released claim keeps the record for another attempt.
    let mut record = NativeRecord::create_at(root.path()).unwrap();
    record.write(&"resume").unwrap();
    let path = record.path();
    std::mem::forget(record);
    drop(NativeClaim::open(&path).unwrap());
    assert!(path.exists());
}
