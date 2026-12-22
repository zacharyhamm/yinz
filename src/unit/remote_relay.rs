use super::*;

#[test]
fn the_relay_uses_the_address_on_which_ssh_arrived() {
    for (connection, expected) in [
        ("192.0.2.7 50000 192.0.2.1 22", Some("192.0.2.1")),
        ("2001:db8::7 50000 2001:db8::1 22", Some("2001:db8::1")),
        // An IPv4 client of an sshd that listens on an IPv6 socket.
        (
            "::ffff:192.0.2.7 50000 ::ffff:192.0.2.1 22",
            Some("192.0.2.1"),
        ),
        ("fe80::7%eth0 50000 fe80::1%eth0 22", None),
        ("192.0.2.7 50000 not-an-address 22", None),
        ("192.0.2.7 50000 192.0.2.1", None),
        ("192.0.2.7 50000 192.0.2.1 22 extra", None),
        ("", None),
    ] {
        assert_eq!(
            server_address(connection),
            expected.map(|address| address.parse().unwrap()),
            "{connection:?}"
        );
    }
}

const FINGERPRINT: &str = "01a0000000000000000000000000000000000000000000000000000000000000";

/// A stand-in for the relay process, and its process ID.
fn relay(script: &str) -> (Child, nix::unistd::Pid) {
    let child = Command::new("/bin/sh")
        .args(["-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = nix::unistd::Pid::from_raw(child.id() as i32);
    (child, pid)
}

fn exists(pid: nix::unistd::Pid) -> bool {
    nix::sys::signal::kill(pid, None).is_ok()
}

#[test]
fn a_ready_relay_is_left_running() {
    let line = serde_json::json!({ "port": 60123, "fingerprint": FINGERPRINT });
    let (child, pid) = relay(&format!("echo '{line}'; exec sleep 1000"));
    let startup = startup(child, yinz_test_support::default_timeout()).unwrap();
    assert_eq!(
        startup,
        Startup::Ready(RelayEndpoint {
            port: 60123,
            fingerprint: FINGERPRINT.to_owned(),
        })
    );
    assert!(exists(pid));
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGKILL).unwrap();
    nix::sys::wait::waitpid(pid, None).unwrap();
}

#[test]
fn a_relay_that_fails_to_start_is_reaped_and_its_error_kept() {
    let (child, pid) = relay("echo 'YINZ_REMOTE_ERROR \"permission\"' >&2; exit 1");
    let failed = startup(child, yinz_test_support::default_timeout()).unwrap();
    assert_eq!(
        failed,
        Startup::Failed("YINZ_REMOTE_ERROR \"permission\"\n".to_owned())
    );
    assert!(!exists(pid));

    let (child, pid) = relay("exit 3");
    let error = startup(child, yinz_test_support::default_timeout()).unwrap_err();
    assert!(
        error.to_string().contains("ended before it was ready"),
        "{error}"
    );
    assert!(!exists(pid));
}

#[test]
fn a_relay_that_never_becomes_ready_is_killed() {
    for (script, timeout, expected) in [
        (
            "exec sleep 1000",
            Duration::from_millis(1),
            "was not ready within",
        ),
        (
            "echo nonsense; exec sleep 1000",
            yinz_test_support::default_timeout(),
            "invalid relay endpoint",
        ),
    ] {
        let (child, pid) = relay(script);
        let error = startup(child, timeout).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert!(!exists(pid), "{script}");
    }
}
