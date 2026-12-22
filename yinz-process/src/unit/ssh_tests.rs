use super::*;

#[test]
fn response_stdout_is_complete_while_stderr_keeps_only_its_tail() {
    let dir = tempfile::tempdir().unwrap();
    let response = dir.path().join("response");
    let stdout: Vec<u8> = (0..INVENTORY_RESPONSE_LIMIT)
        .map(|i| (i % 251) as u8)
        .collect();
    std::fs::write(&response, &stdout).unwrap();
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            "cat \"$1\"; head -c 1048576 /dev/zero >&2; printf 'diagnostic\\n' >&2; exit 7",
            "response-output",
        ])
        .arg(response);

    let output =
        inventory_output(&mut command, yinz_test_support::default_timeout(), None).unwrap();

    assert_eq!(output.status.code(), Some(7));
    assert_eq!(output.stdout, stdout);
    let mut stderr = vec![0; SSH_OUTPUT_CAPACITY - b"diagnostic\n".len()];
    stderr.extend_from_slice(b"diagnostic\n");
    assert_eq!(output.stderr, stderr);
}

#[test]
fn response_stdout_rejects_the_first_excess_byte_before_process_exit() {
    let dir = tempfile::tempdir().unwrap();
    let response = dir.path().join("response");
    std::fs::write(&response, vec![0; INVENTORY_RESPONSE_LIMIT + 1]).unwrap();
    let mut command = Command::new("/bin/sh");
    command
        .args(["-c", "cat \"$1\" && exec /bin/sleep 60", "response-output"])
        .arg(response);
    let error = inventory_output(&mut command, Duration::from_secs(15), None).unwrap_err();
    assert!(error.is::<ResponseTooLarge>(), "{error:#}");
}

#[test]
fn forwarding_uses_configured_child_environment_without_mutating_parent() {
    let dir = tempfile::Builder::new()
        .prefix("yssh-")
        .tempdir_in("/tmp")
        .unwrap();
    let output = dir.path().join("env");
    yinz_test_support::write_warm_script(
        &dir.path().join("ssh"),
        "printf '%s' \"$YINZ_TEST_SSH_VALUE\" > \"$YINZ_TEST_SSH_OUTPUT\"\nexit 1",
    );
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [
            ("PATH".into(), dir.path().to_str().unwrap().into()),
            (
                "YINZ_TEST_SSH_OUTPUT".into(),
                output.to_str().unwrap().into(),
            ),
            ("YINZ_TEST_SSH_VALUE".into(), "configured".into()),
        ]
        .into(),
    );
    let parent_path = std::env::var_os("PATH");
    let parent_value = std::env::var_os("YINZ_TEST_SSH_VALUE");
    assert!(HostForward::start_until(
        "host",
        &SshOptions::default(),
        &dir.path().join("socket"),
        "/remote/socket",
        None,
        Instant::now() + Duration::from_secs(10),
        &env,
        Compression::Off,
    )
    .is_err());
    assert_eq!(std::fs::read_to_string(output).unwrap(), "configured");
    assert_eq!(std::env::var_os("PATH"), parent_path);
    assert_eq!(std::env::var_os("YINZ_TEST_SSH_VALUE"), parent_value);
}

#[test]
fn a_forward_compresses_only_when_asked() {
    let dir = tempfile::Builder::new()
        .prefix("yssh-")
        .tempdir_in("/tmp")
        .unwrap();
    let log = dir.path().join("args");
    yinz_test_support::write_warm_script(
        &dir.path().join("ssh"),
        &format!("printf '%s\\n' \"$@\" > '{}'\nexit 1", log.display()),
    );
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [("PATH".into(), dir.path().to_str().unwrap().into())].into(),
    );
    let args = |compression| {
        assert!(HostForward::start_until(
            "host",
            &SshOptions::default(),
            &dir.path().join("socket"),
            "/remote/socket",
            None,
            Instant::now() + yinz_test_support::default_timeout(),
            &env,
            compression,
        )
        .is_err());
        let args = std::fs::read_to_string(&log).unwrap();
        std::fs::remove_file(&log).unwrap();
        args.lines().map(str::to_owned).collect::<Vec<_>>()
    };
    let plain = args(Compression::Off);
    assert!(
        !plain.iter().any(|arg| arg.contains("Compression")),
        "{plain:?}"
    );
    let mut compressed = args(Compression::On);
    let option = compressed
        .iter()
        .position(|arg| arg == "Compression=yes")
        .unwrap_or_else(|| panic!("{compressed:?}"));
    assert!(option < compressed.iter().position(|arg| arg == "--").unwrap());
    assert_eq!(compressed[option - 1], "-o");
    compressed.drain(option - 1..=option);
    assert_eq!(compressed, plain, "nothing else changes");
}

#[test]
fn pending_cancellation_prevents_ssh_spawning() {
    let cancelled = AtomicBool::new(true);
    for read in [bootstrap_output, response_output, inventory_output] {
        let error = read(
            &mut Command::new("/no/bootstrap/executable"),
            Duration::from_secs(30),
            Some(&cancelled),
        )
        .unwrap_err();
        assert!(error.to_string().contains("Interrupted"));
    }
    let error = HostForward::start(
        "example",
        &SshOptions::default(),
        Path::new("/no/forward/directory/socket"),
        "/remote/socket",
        Some(&cancelled),
    )
    .err()
    .expect("cancelled forward must fail before spawning");
    assert!(error.to_string().contains("Interrupted"));
}

#[test]
fn remote_shell_arguments_are_literal() {
    for value in [
        "",
        "a space",
        "a'quote",
        "$(false); echo unsafe",
        "line\nbreak",
        "--option",
    ] {
        let command = format!("printf '%s' {}", shell_argument(value).unwrap());
        let output = Command::new("/bin/sh")
            .args(["-c", &command])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, value.as_bytes());
    }
    assert!(shell_argument("bad\0argument").is_err());
}

#[test]
fn forwarding_is_owned_bounded_and_uses_keepalives() {
    let args = ssh_forward_args(&SshOptions::default());
    for option in [
        "BatchMode=yes",
        "ControlMaster=no",
        "ControlPath=none",
        "ControlPersist=no",
        "ForkAfterAuthentication=no",
        "ExitOnForwardFailure=no",
        "ServerAliveInterval=15",
        "ServerAliveCountMax=3",
    ] {
        assert!(args.iter().any(|arg| arg == option), "{option}");
    }
    assert_eq!(
        forward_path(Path::new("/tmp/a:b\\c")).unwrap(),
        "/tmp/a\\:b\\\\c"
    );
    assert!(forward_path(Path::new("relative")).is_err());
    assert!(forward_path(Path::new("/tmp/bad\npath")).is_err());
}

#[test]
fn forwarding_paths_escape_percent_tokens() {
    for (path, expected) in [
        ("/tmp/%h", "/tmp/%%h"),
        ("/tmp/%q", "/tmp/%%q"),
        ("/tmp/trailing%", "/tmp/trailing%%"),
        ("/tmp/%%", "/tmp/%%%%"),
        ("/tmp/%%%h", "/tmp/%%%%%%h"),
        (r"/tmp/%h:a\b${HOME}", r"/tmp/%%h\:a\\b$\{HOME}"),
        (r"/tmp/\%q:${%h}%", r"/tmp/\\%%q\:$\{%%h}%%"),
    ] {
        assert_eq!(forward_path(Path::new(path)).unwrap(), expected, "{path}");
    }
}

#[test]
fn dropping_a_forward_reaps_its_child_and_removes_only_its_socket() {
    let dir = tempfile::tempdir().unwrap();
    let ours = dir.path().join("ours.sock");
    let other = dir.path().join("other.sock");
    let _ours = std::os::unix::net::UnixListener::bind(&ours).unwrap();
    let _other = std::os::unix::net::UnixListener::bind(&other).unwrap();
    let ssh = Command::new("/bin/sh")
        .args(["-c", "exec sleep 60"])
        .spawn()
        .unwrap();
    let pid = nix::unistd::Pid::from_raw(ssh.id() as i32);
    drop(HostForward {
        host: "example".into(),
        local_socket: ours.clone(),
        ssh,
        stderr: None,
    });
    assert!(!ours.exists());
    assert!(other.exists());
    assert_eq!(
        nix::sys::wait::waitpid(pid, Some(nix::sys::wait::WaitPidFlag::WNOHANG)),
        Err(nix::errno::Errno::ECHILD)
    );
}

#[test]
fn existing_forward_socket_is_never_claimed_or_removed() {
    let dir = tempfile::Builder::new()
        .prefix("yssh-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("existing.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    assert!(HostForward::start(
        "example",
        &SshOptions::default(),
        &socket,
        "/remote/socket",
        None
    )
    .is_err());
    assert!(socket.exists());
    assert_eq!(
        forward_path(Path::new("/tmp/${HOME}")).unwrap(),
        "/tmp/$\\{HOME}"
    );
    for host in [
        "-option",
        "host;id",
        "$(id)",
        "user@host\n",
        "user@host`id`",
    ] {
        assert!(validate_ssh_host(host).is_err());
    }
}

#[derive(Clone, Copy)]
enum BacklogOutcome {
    Cancel,
    Deadline,
    Relieve,
}

fn check_forward_readiness(outcome: BacklogOutcome) {
    use nix::sys::socket::{self, AddressFamily, SockFlag, SockType, UnixAddr};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;

    let dir = tempfile::Builder::new()
        .prefix("yssh-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket_path = dir.path().join("forward.sock");
    yinz_test_support::write_warm_script(&dir.path().join("ssh"), "exec /bin/sleep 60");
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [("PATH".into(), dir.path().to_str().unwrap().into())].into(),
    );
    let forward = HostForward::spawn(
        "example",
        &SshOptions::default(),
        &socket_path,
        "/remote",
        &env,
        Compression::Off,
    )
    .unwrap();
    let pid = nix::unistd::Pid::from_raw(forward.ssh.id() as i32);

    // The fixture holds all accepts independently of the SSH child's lifetime.
    let listener = UnixListener::bind(&socket_path).unwrap();
    // Safety: listen changes the backlog of the live Unix listener owned by this fixture.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
    let addr = UnixAddr::new(&socket_path).unwrap();
    let full_errno = if cfg!(target_os = "linux") {
        nix::errno::Errno::EAGAIN
    } else {
        nix::errno::Errno::ECONNREFUSED
    };
    let mut clients = Vec::new();
    let mut saturated = false;
    for _ in 0..64 {
        let client = socket::socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::empty(),
            None,
        )
        .unwrap();
        let flags = nix::fcntl::OFlag::O_NONBLOCK;
        nix::fcntl::fcntl(&client, nix::fcntl::FcntlArg::F_SETFL(flags)).unwrap();
        match socket::connect(client.as_raw_fd(), &addr) {
            Ok(()) => clients.push(client),
            Err(error) if error == full_errno => {
                saturated = true;
                break;
            },
            Err(error) => panic!("fill forward backlog: {error}"),
        }
    }
    assert!(saturated);

    let cleanup_budget = Duration::from_secs(2);
    let deadline = Instant::now()
        + match outcome {
            BacklogOutcome::Deadline => Duration::from_millis(750),
            _ => yinz_test_support::default_timeout(),
        };
    let cancelled = Arc::new(AtomicBool::new(false));
    let (observed, probe) = mpsc::sync_channel(1);
    let (finished, result) = mpsc::channel();
    let worker = std::thread::spawn({
        let cancelled = cancelled.clone();
        move || {
            let mut first = true;
            let result = forward.wait_until(deadline, Some(&cancelled), |probe| {
                if std::mem::take(&mut first) {
                    observed
                        .send(probe.as_ref().err().and_then(std::io::Error::raw_os_error))
                        .ok();
                }
            });
            finished.send((Instant::now(), result)).ok();
        }
    });

    let first_probe = probe.recv_timeout(cleanup_budget);
    let cleanup_start = match outcome {
        BacklogOutcome::Cancel => {
            let started = Instant::now();
            cancelled.store(true, Ordering::Release);
            started
        },
        BacklogOutcome::Deadline => deadline,
        BacklogOutcome::Relieve => {
            if first_probe == Ok(Some(full_errno as i32)) {
                drop(listener.accept().unwrap());
            }
            Instant::now()
        },
    };
    let completed = result
        .recv_timeout((cleanup_start + cleanup_budget).saturating_duration_since(Instant::now()));
    // A watchdog releases the queue only after the observation or completion check fails,
    // so the old blocking connect cannot hang this test or pass by accepting a connection.
    drop(listener);
    drop(clients);
    worker.join().unwrap();
    assert_eq!(
        first_probe,
        Ok(Some(full_errno as i32)),
        "first readiness probe"
    );
    let (completed, result) = completed.expect("readiness worker did not finish within the budget");
    assert!(completed <= cleanup_start + cleanup_budget);
    match outcome {
        BacklogOutcome::Cancel => {
            assert!(result.err().unwrap().to_string().contains("Interrupted"))
        },
        BacklogOutcome::Deadline => {
            assert!(completed >= deadline);
            assert!(result
                .err()
                .unwrap()
                .to_string()
                .contains("timed out waiting"));
        },
        BacklogOutcome::Relieve => {
            let forward = result.unwrap();
            assert!(forward.socket().exists());
            drop(forward);
        },
    }
    assert!(!socket_path.exists());
    assert_eq!(
        nix::sys::wait::waitpid(pid, Some(nix::sys::wait::WaitPidFlag::WNOHANG)),
        Err(nix::errno::Errno::ECHILD)
    );
}

#[test]
fn forward_readiness_cancels_with_the_backlog_held_full() {
    check_forward_readiness(BacklogOutcome::Cancel);
}

#[test]
fn forward_readiness_times_out_with_the_backlog_held_full() {
    check_forward_readiness(BacklogOutcome::Deadline);
}

#[test]
fn forward_readiness_connects_when_a_backlog_slot_frees() {
    check_forward_readiness(BacklogOutcome::Relieve);
}

#[test]
fn forward_readiness_preserves_an_exited_childs_diagnostic_at_the_deadline() {
    let dir = tempfile::Builder::new()
        .prefix("yssh-")
        .tempdir_in("/tmp")
        .unwrap();
    yinz_test_support::write_warm_script(
        &dir.path().join("ssh"),
        "printf 'Host key verification failed.\\n' >&2\nexit 255",
    );
    let env = yinz_types::envs::EnvironmentVariables::from_data(
        [("PATH".into(), dir.path().to_str().unwrap().into())].into(),
    );
    for is_cancelled in [false, true] {
        let path = dir.path().join("forward.sock");
        let mut forward = HostForward::spawn(
            "example",
            &SshOptions::default(),
            &path,
            "/remote",
            &env,
            Compression::Off,
        )
        .unwrap();
        assert_eq!(forward.ssh.wait().unwrap().code(), Some(255));
        let cancelled = AtomicBool::new(is_cancelled);
        let error = forward
            .wait_until(Instant::now(), Some(&cancelled), |_| {
                panic!("readiness must not probe after the deadline")
            })
            .err()
            .expect("expired forward cannot become ready");
        if is_cancelled {
            assert!(error.to_string().contains("Interrupted"));
        } else {
            assert_eq!(
                error.root_cause().to_string(),
                "Host key verification failed."
            );
        }
        assert!(!path.exists());
    }
}

#[test]
fn inventory_bootstrap_cancellation_reaps_child_and_distinguishes_expiry() {
    for cancel in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("pid");
        let executable = dir.path().join("pending-ssh");
        yinz_test_support::write_warm_script(&executable, "echo $$ > \"$1\"\nexec /bin/sleep 120");
        let flag = AtomicBool::new(false);
        let budget = if cancel {
            Duration::from_secs(60)
        } else {
            Duration::from_secs(2)
        };
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                bootstrap_output(Command::new(executable).arg(&pidfile), budget, Some(&flag))
            });
            let deadline = Instant::now() + yinz_test_support::default_timeout();
            let pid = loop {
                if let Some(pid) = std::fs::read_to_string(&pidfile)
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok())
                {
                    break pid;
                }
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            };
            if cancel {
                flag.store(true, Ordering::Release);
            }
            let error = worker.join().unwrap().unwrap_err().to_string();
            assert!(
                error.contains(if cancel { "Interrupted" } else { "timed out" }),
                "{error}"
            );
            assert_eq!(
                nix::sys::wait::waitpid(
                    nix::unistd::Pid::from_raw(pid),
                    Some(nix::sys::wait::WaitPidFlag::WNOHANG)
                ),
                Err(nix::errno::Errno::ECHILD)
            );
        });
    }
}
