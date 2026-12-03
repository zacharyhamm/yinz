use super::*;
use std::{
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    sync::mpsc,
};

// The previous helper and successor serialized this request on the lease socket.
#[derive(Serialize, Deserialize)]
enum LegacyRequest {
    Adopt(Lease),
}

fn lease_record() -> (tempfile::TempDir, PathBuf, Lease) {
    let root = tempfile::Builder::new()
        .prefix("clipboard-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .unwrap();
    let record = root.path().join("resume");
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&record)
        .unwrap();
    let lease = Lease::new(&record, uuid::Uuid::new_v4()).unwrap();
    (root, record, lease)
}

#[test]
fn clipboard_owner_copies_text_larger_than_the_resume_limit() {
    let text = "\u{1b}界\n".repeat(MAX_RESUME_BYTES / 5 + 1);
    assert!(text.len() > MAX_RESUME_BYTES);
    std::thread::scope(|scope| {
        let (stream, peer) = UnixStream::pair().unwrap();
        let server = scope.spawn(|| {
            let mut copied = Vec::new();
            serve_commands(peer, |primary, text| {
                copied.push((primary, text));
                true
            })
            .unwrap();
            copied
        });
        let mut owner = Owner { stream };
        owner.set(false, &text).unwrap();
        owner.set(true, &text).unwrap();
        drop(owner);
        assert_eq!(
            server.join().unwrap(),
            [(false, text.clone()), (true, text)]
        );
    });
}

#[test]
fn clipboard_owner_late_copy_reply_cannot_acknowledge_a_refused_lease() {
    std::thread::scope(|scope| {
        let (stream, peer) = UnixStream::pair().unwrap();
        let (started, desktop_started) = mpsc::channel();
        let (release_copy, release) = mpsc::channel();
        let server = scope.spawn(move || {
            serve_commands(peer, |_, text| {
                assert_eq!(text, "late copy");
                started.send(()).unwrap();
                release.recv_timeout(TIMEOUT).unwrap();
                true
            })
            .unwrap();
        });
        let mut owner = Owner { stream };
        let deadline = Instant::now() + TIMEOUT;
        let mut command = owner
            .request(Request::Set { primary: false }, deadline)
            .unwrap();
        write_all(
            &mut command,
            &(b"late copy".len() as u64).to_be_bytes(),
            deadline,
        )
        .unwrap();
        write_all(&mut command, b"late copy", deadline).unwrap();
        desktop_started.recv_timeout(TIMEOUT).unwrap();
        let error = receive_ack(&mut command, Instant::now()).unwrap_err();
        assert!(format!("{error:#}").contains("deadline elapsed"));
        drop(command);

        release_copy.send(()).unwrap();
        let root = tempfile::tempdir().unwrap();
        let lease = Lease {
            operation: uuid::Uuid::new_v4(),
            nonce: uuid::Uuid::new_v4(),
            device: 0,
            inode: 0,
        };
        let error = owner.arm(root.path().join("missing"), lease).unwrap_err();
        assert!(error.to_string().contains("owner refused"));
        owner.disarm().unwrap();
        drop(owner);
        server.join().unwrap();
    });
}

#[test]
fn clipboard_owner_rejects_incomplete_copies_and_keeps_serving() {
    std::thread::scope(|scope| {
        let (stream, peer) = UnixStream::pair().unwrap();
        let server = scope.spawn(|| {
            serve_commands(peer, |_, text| {
                assert_eq!(text, "complete");
                true
            })
            .unwrap();
        });
        let mut owner = Owner { stream };
        let deadline = Instant::now() + TIMEOUT;
        let mut command = owner
            .request(Request::Set { primary: false }, deadline)
            .unwrap();
        write_all(&mut command, &10u64.to_be_bytes(), deadline).unwrap();
        write_all(&mut command, b"truncated", deadline).unwrap();
        drop(command);
        owner.set(false, "complete").unwrap();
        drop(owner);
        server.join().unwrap();
    });
}

#[test]
fn clipboard_owner_rejects_old_successor_and_accepts_current_lease_retry() {
    std::thread::scope(|scope| {
        let (root, record, lease) = lease_record();
        let (stream, peer) = UnixStream::pair().unwrap();
        let server = scope.spawn(|| {
            let mut copied = Vec::new();
            serve_commands(peer, |_, text| {
                copied.push(text);
                true
            })
            .unwrap();
            copied
        });
        let mut owner = Owner { stream };
        owner.set(false, "source").unwrap();
        owner.arm(record.clone(), lease.clone()).unwrap();
        drop(owner);

        let socket = root.path().join(OWNER_SOCKET);
        let mut legacy = UnixStream::connect(&socket).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        send(&mut legacy, &LegacyRequest::Adopt(lease.clone()), deadline).unwrap();
        let refused: Reply = receive(&mut legacy, deadline).unwrap();
        assert!(matches!(refused, Reply::Refused));
        drop(legacy);

        let mut incompatible = UnixStream::connect(&socket).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        send(
            &mut incompatible,
            &Request::AdoptOwner {
                revision: REVISION + 1,
                lease: lease.clone(),
            },
            deadline,
        )
        .unwrap();
        let refused: Reply = receive(&mut incompatible, deadline).unwrap();
        assert!(matches!(refused, Reply::Refused));
        drop(incompatible);

        let mut successor = Owner::adopt(&record, lease).unwrap();
        successor.set(false, "successor").unwrap();
        fs::remove_file(&record).unwrap();
        let (_next_root, next_record, next_lease) = lease_record();
        successor
            .arm(next_record.clone(), next_lease.clone())
            .unwrap();
        drop(successor);

        let mut next = Owner::adopt(&next_record, next_lease).unwrap();
        next.set(true, "next successor").unwrap();
        // A detached helper with a still-linked record intentionally waits for a retry.
        fs::remove_file(&next_record).unwrap();
        drop(next);
        assert_eq!(
            server.join().unwrap(),
            ["source", "successor", "next successor"]
        );
    });
}

#[test]
fn clipboard_owner_rejects_unversioned_adoption_acknowledgement() {
    let (root, record, lease) = lease_record();
    let listener = UnixListener::bind(root.path().join(OWNER_SOCKET)).unwrap();
    std::thread::scope(|scope| {
        let peer = scope.spawn(|| {
            assert!(wait_readable(&listener, TIMEOUT).unwrap());
            let (mut stream, _) = listener.accept().unwrap();
            let deadline = Instant::now() + TIMEOUT;
            assert!(receive::<LegacyRequest>(&mut stream, deadline).is_err());
            // Even a peer that incorrectly acknowledges cannot certify the new framing.
            send(&mut stream, &"Accepted", deadline).unwrap();
        });
        let error = Owner::adopt(&record, lease).err().unwrap();
        assert!(error.to_string().contains("required command revision"));
        assert!(record.is_file());
        peer.join().unwrap();
    });
}

#[test]
fn native_resume_checks_published_successor_and_clipboard_owner_revisions() {
    use yinz_client::update::{require_native_successor, resume::NATIVE_RECORD_VERSION};

    let directory = tempfile::tempdir().unwrap();
    for (name, record_version, owner_revision, required_owner, expected_error) in [
        (
            "matching",
            Some(NATIVE_RECORD_VERSION),
            Some(REVISION),
            Some(REVISION),
            None,
        ),
        (
            "different-owner",
            Some(NATIVE_RECORD_VERSION),
            Some(REVISION + 1),
            Some(REVISION),
            Some("incompatible with the live clipboard owner"),
        ),
        (
            "absent-owner",
            Some(NATIVE_RECORD_VERSION),
            None,
            Some(REVISION),
            Some("incompatible with the live clipboard owner"),
        ),
        (
            "no-live-owner",
            Some(NATIVE_RECORD_VERSION),
            None,
            None,
            None,
        ),
        (
            "different-record",
            Some(NATIVE_RECORD_VERSION + 1),
            Some(REVISION),
            Some(REVISION),
            Some("cannot decode this native resume record"),
        ),
        (
            "absent-record",
            None,
            Some(REVISION),
            Some(REVISION),
            Some("cannot decode this native resume record"),
        ),
        (
            "absent-record-no-live-owner",
            None,
            None,
            None,
            Some("cannot decode this native resume record"),
        ),
    ] {
        let executable = directory.path().join(name);
        let mut report = serde_json::json!({
            "build_version": "0.0.0",
            "client_server": 1,
            "ssh_bootstrap": 1,
            "update": 1,
            "migration": 1,
        });
        if let Some(version) = record_version {
            report["native_resume_record"] = version.into();
        }
        if let Some(revision) = owner_revision {
            report["native_clipboard_owner"] = revision.into();
        }
        yinz_test_support::write_warm_script(
            &executable,
            &format!("[ \"$1\" = '--update-capabilities' ] || exit 1\nprintf '%s\\n' '{report}'\n"),
        );
        let result = require_native_successor(&executable, required_owner, TIMEOUT);
        match expected_error {
            None => result.unwrap(),
            Some(message) => {
                let error = result.unwrap_err();
                assert!(error.to_string().contains(message), "{name}: {error:#}");
            },
        }
    }
}
