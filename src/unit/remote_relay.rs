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
    let (mut child, pid) = relay(&format!("echo '{line}'; exec sleep 1000"));
    let startup = startup(&mut child, yinz_test_support::default_timeout()).unwrap();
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
    let (mut child, pid) = relay("echo 'YINZ_REMOTE_ERROR \"permission\"' >&2; exit 1");
    let failed = startup(&mut child, yinz_test_support::default_timeout()).unwrap();
    assert_eq!(
        failed,
        Startup::Failed("YINZ_REMOTE_ERROR \"permission\"\n".to_owned())
    );
    assert!(!exists(pid));

    let (mut child, pid) = relay("exit 3");
    let error = startup(&mut child, yinz_test_support::default_timeout()).unwrap_err();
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
        let (mut child, pid) = relay(script);
        let error = startup(&mut child, timeout).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert!(!exists(pid), "{script}");
    }
}

const ENDPOINT: &str = "{\"port\":60123,\"fingerprint\":\"01a0000000000000000000000000000000000000000000000000000000000000\"}\n";

fn endpoint() -> RelayEndpoint {
    RelayEndpoint {
        port: 60123,
        fingerprint: FINGERPRINT.to_owned(),
    }
}

/// Holds a stand-in that never ends by itself, whose client sends `input` and then nothing more.
fn held(input: &'static str) -> (Held, bool) {
    let (mut child, pid) = relay("exec sleep 1000");
    let answer = read_answer(input.as_bytes()).unwrap();
    let mut output = Vec::new();
    let limit = yinz_test_support::default_timeout();
    let held = hold(&mut child, &endpoint(), &mut output, &answer, limit).unwrap();
    assert_eq!(output, ENDPOINT.as_bytes());
    let running = exists(pid);
    end(&mut child);
    (held, running)
}

#[test]
fn only_the_keep_line_lets_the_relay_run_on() {
    assert_eq!(held("keep\n"), (Held::Kept, true));
    // Later input has no meaning.
    assert_eq!(held("keep\nmore\n"), (Held::Kept, true));
    for input in ["", "keep", "\n", "keeper\n", "drop\n", "KEEP\n"] {
        assert_eq!(held(input), (Held::Abandoned, false), "{input:?}");
    }
}

#[test]
fn a_client_that_cannot_read_the_endpoint_has_abandoned_the_relay() {
    struct Closed;
    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (mut child, pid) = relay("exec sleep 1000");
    // Its input is still open.
    let (_open, answer) = mpsc::channel();
    let limit = yinz_test_support::default_timeout();
    let held = hold(&mut child, &endpoint(), &mut Closed, &answer, limit).unwrap();
    assert_eq!(held, Held::Abandoned);
    assert!(!exists(pid));
}

#[test]
fn a_silent_client_holds_the_relay_until_it_ends_or_the_limit() {
    let (_open, answer) = mpsc::channel();
    let (mut child, pid) = relay("exit 3");
    let limit = yinz_test_support::default_timeout();
    let held = hold(&mut child, &endpoint(), &mut Vec::new(), &answer, limit).unwrap();
    assert!(
        matches!(held, Held::Ended(status) if status.code() == Some(3)),
        "{held:?}"
    );
    assert!(!exists(pid));

    let (mut child, pid) = relay("exec sleep 1000");
    let limit = Duration::from_millis(1);
    let held = hold(&mut child, &endpoint(), &mut Vec::new(), &answer, limit).unwrap();
    assert_eq!(held, Held::Kept);
    assert!(exists(pid));
    end(&mut child);
}

#[test]
fn a_host_without_a_free_port_says_so_in_its_category() {
    let taken = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    let error = bind(Some("127.0.0.1".parse().unwrap()), port..=port).unwrap_err();
    let category = error
        .downcast_ref::<BootstrapError>()
        .map(|error| error.category);
    assert_eq!(category, Some(BootstrapCategory::RelayPort), "{error:#}");
    assert!(error.to_string().contains("in use"), "{error:#}");
    assert_eq!(
        serde_json::to_string(&BootstrapCategory::RelayPort).unwrap(),
        "\"relay_port\""
    );
}
