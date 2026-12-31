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
        teardown: Teardown::Kill,
        tunnel: None,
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
                    let _ =
                        observed.send(probe.as_ref().err().and_then(std::io::Error::raw_os_error));
                }
            });
            let _ = finished.send((Instant::now(), result));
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

fn sh(script: &str) -> Command {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", script]);
    command
}

fn soon() -> Instant {
    Instant::now() + yinz_test_support::default_timeout()
}

fn pid(child: &Child) -> nix::unistd::Pid {
    nix::unistd::Pid::from_raw(child.id() as i32)
}

fn reaped(pid: nix::unistd::Pid) -> bool {
    nix::sys::wait::waitpid(pid, Some(nix::sys::wait::WaitPidFlag::WNOHANG))
        == Err(nix::errno::Errno::ECHILD)
}

/// A stand-in for a tunnel's helper, in a directory of its own.
struct Tunnel {
    dir: tempfile::TempDir,
    socket: PathBuf,
}

impl Tunnel {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("yssh-")
            .tempdir_in("/tmp")
            .unwrap();
        let socket = dir.path().join("t.sock");
        Self { dir, socket }
    }

    fn start(&self, script: &str, deadline: Instant) -> (HostForward, FirstLine) {
        let mut command = sh(script);
        command.current_dir(self.dir.path());
        HostForward::start_tunnel(
            "host",
            command,
            &self.socket,
            "the identity",
            None,
            deadline,
        )
        .unwrap()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(name)).unwrap()
    }
}

#[test]
fn a_tunnel_gets_its_identity_and_ends_with_its_stdin() {
    let tunnel = Tunnel::new();
    let (forward, first) = tunnel.start(
        "read -r line; echo \"$line\" > identity; : > t.sock; echo ready; \
         read -r more; echo \"end:$more\" > ended",
        soon(),
    );
    assert_eq!(first, FirstLine::Line("ready".into()));
    assert_eq!(tunnel.read("identity"), "the identity\n");
    assert!(!tunnel.dir.path().join("ended").exists());
    let pid = pid(&forward.ssh);
    drop(forward);
    // It was not killed, but had the time to finish.
    assert_eq!(tunnel.read("ended"), "end:\n");
    assert!(reaped(pid));
    assert!(!tunnel.socket.exists());
}

#[test]
fn a_tunnel_that_ignores_the_end_of_its_stdin_is_killed_after_the_limit() {
    let tunnel = Tunnel::new();
    let (forward, first) = tunnel.start("echo ready; exec sleep 1000", soon());
    assert_eq!(first, FirstLine::Line("ready".into()));
    let pid = pid(&forward.ssh);
    let start = Instant::now();
    drop(forward);
    assert!(start.elapsed() >= TUNNEL_CLOSE_LIMIT);
    assert!(reaped(pid));
}

#[test]
fn a_tunnel_reports_how_it_failed_to_start() {
    let tunnel = Tunnel::new();
    let (mut forward, first) = tunnel.start(
        "echo unreachable; sleep 0.1; echo 'Error: no answer' >&2; exit 1",
        soon(),
    );
    assert_eq!(first, FirstLine::Line("unreachable".into()));
    assert_eq!(forward.final_diagnostics().unwrap(), "Error: no answer");

    // It never reads the identity.
    let (mut forward, first) = tunnel.start("echo 'Error: bad' >&2; exit 1", soon());
    assert_eq!(first, FirstLine::Ended(String::new()));
    assert_eq!(forward.final_diagnostics().unwrap(), "Error: bad");
    drop(forward);

    let (forward, first) = tunnel.start(
        "read -r line; read -r end",
        Instant::now() + Duration::from_millis(20),
    );
    assert_eq!(first, FirstLine::Expired);
    let pid = pid(&forward.ssh);
    drop(forward);
    assert!(reaped(pid));
}

/// The helper has one thread, which a full pipe would stop.
#[test]
fn a_tunnels_later_status_lines_are_read_until_it_ends() {
    let tunnel = Tunnel::new();
    let (mut forward, first) = tunnel.start(
        "echo ready; i=0; while [ $i -lt 20000 ]; do echo contact-lost; i=$((i+1)); done; \
         echo done >&2",
        soon(),
    );
    assert_eq!(first, FirstLine::Line("ready".into()));
    let status = wait_exit(&mut forward.ssh, None, soon()).unwrap();
    assert!(status.is_some_and(|status| status.success()), "{status:?}");
}

#[test]
fn a_tunnel_restoration_buffered_through_sleep_keeps_the_helpers_observation() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    let sleep = Duration::from_secs(60);
    let before = SystemTime::now() - sleep;
    writeln!(writer, "contact-lost").unwrap();
    writeln!(writer, "{}", TunnelReport::restoration_line(before)).unwrap();
    // The reader runs only at the simulated wake, with both reports queued.
    let wake = before + sleep;
    let mut lines = BufReader::new(reader).lines();
    let mut read = || TunnelReport::from_line("host", &lines.next().unwrap().unwrap()).unwrap();
    assert_eq!(read().status, TunnelStatus::ContactLost);
    let report = read();
    assert_eq!(report.status, TunnelStatus::InContact);
    assert_eq!(
        wake.duration_since(report.restored_at.unwrap().0).unwrap(),
        sleep
    );
    assert!(TunnelReport::from_line("host", "contact-restored invalid").is_none());
}

#[test]
fn a_tunnels_reports_change_its_status_until_it_ends() {
    let tunnel = Tunnel::new();
    // The first restoration is followed immediately by a sample, which must preserve
    // the timestamp. The second uses the bare line an older helper sends.
    let (mut forward, first) = tunnel.start(
        "test \"$YINZ_TUNNEL_REPORT_TIME\" = 1 && test \"$YINZ_TUNNEL_REPORT_STATS\" = 1 || exit 1; \
         read -r line; echo ready; \
         read -r go; echo checking-contact; read -r line; echo \"$line\"; \
         echo 'stats {\"rtt_us\":1200,\"min_rtt_us\":820,\"sent_packets\":24,\"lost_packets\":1}'; \
         read -r go; echo contact-lost; read -r go; echo other; \
         echo contact-restored; read -r go; echo contact-lost; exit 1",
        soon(),
    );
    assert_eq!(first, FirstLine::Line("ready".into()));
    assert_eq!(
        forward.tunnel_report(),
        Some(TunnelReport {
            stats: None,
            status: TunnelStatus::InContact,
            restored_at: None,
        })
    );
    let wall = SystemTime::now();
    let timed = TunnelReport::restoration_line(wall);
    for (line, expected, restored) in [
        ("go", TunnelStatus::CheckingContact, None),
        (timed.as_str(), TunnelStatus::InContact, Some(wall)),
        ("go", TunnelStatus::ContactLost, None),
        ("go", TunnelStatus::InContact, None),
        ("go", TunnelStatus::Ended, None),
    ] {
        writeln!(forward.ssh.stdin.as_mut().unwrap(), "{line}").unwrap();
        let deadline = soon();
        while !forward.tunnel_report().is_some_and(|report| {
            report.status == expected && (restored.is_none() || report.stats.is_some())
        }) {
            assert!(Instant::now() < deadline, "timed out for {expected:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
        let report = forward.tunnel_report().unwrap();
        assert_eq!(report.restored_at.map(|(wall, _)| wall), restored);
        assert_eq!(
            report.stats,
            restored.map(|_| QuicStats {
                rtt_us: 1200,
                min_rtt_us: 820,
                sent_packets: 24,
                lost_packets: 1,
            })
        );
    }
}

#[test]
fn an_openssh_forward_has_no_tunnel_status() {
    let tunnel = Tunnel::new();
    let forward = HostForward::spawn_child("host", sh("exec sleep 1000"), &tunnel.socket).unwrap();
    assert_eq!(forward.tunnel_status(), None);
}

#[test]
fn a_cancelled_tunnel_start_leaves_no_helper() {
    let tunnel = Tunnel::new();
    let cancelled = AtomicBool::new(false);
    let marker = tunnel.dir.path().join("pid");
    let mut command = sh("echo $$ > part; mv part pid; read -r line; read -r end");
    command.current_dir(tunnel.dir.path());
    let error = std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = soon();
            while !marker.exists() && Instant::now() < deadline {
                std::thread::yield_now();
            }
            cancelled.store(true, Ordering::Release);
        });
        HostForward::start_tunnel(
            "host",
            command,
            &tunnel.socket,
            "the identity",
            Some(&cancelled),
            soon(),
        )
        .err()
        .unwrap()
    });
    assert!(format!("{error:#}").contains("Interrupted"), "{error:#}");
    let pid = nix::unistd::Pid::from_raw(tunnel.read("pid").trim().parse().unwrap());
    assert!(reaped(pid));
}

fn holding(script: &str) -> (HeldSsh, String) {
    match HeldSsh::start(sh(script), None, soon()).unwrap() {
        HeldStart::Holding(held, line) => (held, line),
        HeldStart::Exited(output) => panic!("{output:?}"),
    }
}

#[test]
fn a_held_command_learns_whether_it_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let answer = dir.path().join("answer");
    let script = format!(
        "echo endpoint; read -r answer; echo \"$answer\" > '{}'",
        answer.display()
    );
    let (mut held, line) = holding(&script);
    assert_eq!(line, "endpoint");
    held.keep().unwrap();
    let kept = pid(&held.ssh);
    held.finish(None, soon()).unwrap();
    assert_eq!(std::fs::read_to_string(&answer).unwrap(), "keep\n");
    assert!(reaped(kept));

    std::fs::remove_file(&answer).unwrap();
    let (held, _) = holding(&script);
    let abandoned = pid(&held.ssh);
    drop(held);
    assert!(reaped(abandoned));
    assert!(!answer.exists(), "a killed ssh passes nothing on");
}

#[test]
fn a_command_that_ended_with_its_line_can_still_be_kept() {
    let (mut held, line) = holding("echo endpoint");
    assert_eq!(line, "endpoint");
    wait_exit(&mut held.ssh, None, soon()).unwrap().unwrap();
    held.keep().unwrap();
    held.finish(None, soon()).unwrap();
}

#[test]
fn a_held_command_that_fails_keeps_its_diagnostic() {
    let start = HeldSsh::start(sh("printf half; echo refused >&2; exit 2"), None, soon());
    let HeldStart::Exited(output) = start.unwrap() else {
        panic!("nothing was reported");
    };
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(output.stdout, b"half");
    assert_eq!(output.stderr, b"refused\n");

    let (mut held, _) = holding("echo endpoint; read -r answer; echo broke >&2; exit 3");
    held.keep().unwrap();
    let error = format!("{:#}", held.finish(None, soon()).unwrap_err());
    assert!(
        error.contains("exit status: 3") && error.contains("broke"),
        "{error}"
    );
}

#[test]
fn a_held_command_is_bounded_and_reaped() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("pid");
    let script = |rest: &str| format!("echo $$ > '{}'; {rest}", marker.display());
    let gone = || {
        let pid = std::fs::read_to_string(&marker).unwrap();
        reaped(nix::unistd::Pid::from_raw(pid.trim().parse().unwrap()))
    };

    let long = script("head -c 10000 /dev/zero; exec sleep 1000");
    let error = HeldSsh::start(sh(&long), None, soon()).err().unwrap();
    assert!(error.to_string().contains("too long"), "{error:#}");
    assert!(gone());

    let started = Instant::now();
    let limit = Duration::from_secs(1);
    let error = HeldSsh::start(sh(&script("exec sleep 1000")), None, started + limit)
        .err()
        .unwrap();
    assert!(error.to_string().contains("timed out"), "{error:#}");
    assert!(started.elapsed() >= limit);
    assert!(gone());

    let (mut held, _) = holding("echo endpoint; exec sleep 1000");
    held.keep().unwrap();
    let pid = pid(&held.ssh);
    let cancelled = AtomicBool::new(true);
    let error = held.finish(Some(&cancelled), soon()).unwrap_err();
    assert!(error.to_string().contains("Interrupted"), "{error:#}");
    assert!(reaped(pid));
}
