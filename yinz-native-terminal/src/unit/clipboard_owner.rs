use super::*;
use std::sync::mpsc;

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
fn clipboard_owner_accepts_commands_after_lease_adoption() {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    std::thread::scope(|scope| {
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
        let mut successor = Owner::adopt(&record, lease).unwrap();
        successor.set(false, "successor").unwrap();
        // A detached helper with a still-linked record intentionally waits for a retry.
        fs::remove_file(&record).unwrap();
        drop(successor);
        assert_eq!(server.join().unwrap(), ["source", "successor"]);
    });
}
