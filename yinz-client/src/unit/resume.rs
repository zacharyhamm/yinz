use super::*;

#[test]
fn resume_decodes_legacy_fixture_without_a_discriminator() {
    let bytes = include_bytes!("fixtures/client-resume-legacy.json");
    assert!(matches!(kind(bytes).unwrap(), Kind::Ansi));
    let record = Resume::decode(bytes, &yinz_runtime::ConfigSearch::empty()).unwrap();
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
    retry.consume().unwrap();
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
    assert!(claim.consume().is_err());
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
        version: 1,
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

#[cfg(target_os = "linux")]
#[test]
fn native_resume_finds_a_short_private_root_and_binds_a_recovery_socket() {
    use std::os::unix::net::UnixListener;
    let short = tempfile::tempdir_in("/tmp").unwrap();
    let long = short.path().join("x".repeat(115));
    std::fs::create_dir(&long).unwrap();
    assert!(NativeRecord::create_in(&[&long]).is_err());
    let record = NativeRecord::create_in(&[&long, short.path()]).unwrap();
    let socket = record.entry.directory.join(OWNER_SOCKET);
    let listener = UnixListener::bind(&socket).unwrap();
    assert!(socket.exists());
    drop(listener);
    std::fs::remove_file(socket).unwrap();

    let directory = short.path().canonicalize().unwrap();
    let name = "x".repeat(yinz_runtime::paths::max_session_name_bytes(&directory));
    let exact = directory.join(&name);
    let over = directory.join(format!("{name}x"));
    yinz_runtime::paths::validate_unix_socket_path(&exact).unwrap();
    assert!(yinz_runtime::paths::validate_unix_socket_path(&over).is_err());
    UnixListener::bind(&exact).unwrap();
    assert!(UnixListener::bind(&over).is_err());
}
