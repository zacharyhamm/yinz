//! Native frames from a real session, through the production protobuf writer.
#![cfg(unix)]
use std::os::unix::process::CommandExt;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Output, Stdio},
    time::{Duration, Instant},
};
use yinz_native_terminal::emulation::terminal::TerminalState;
use yinz_types::structured_render::{decode, FrameHeader, GeometryRecord};
#[path = "missed_server.rs"]
mod missed_server;
#[path = "real_fixture.rs"]
mod real_fixture;
use missed_server::{missed_server, with_every_server_responding};

const CONTENT: &str = "native-frame-marker";

struct NativeFixture {
    fixture: real_fixture::RealFixture,
    config: PathBuf,
    config_dir: PathBuf,
    layout: PathBuf,
    cache: PathBuf,
    log: PathBuf,
}

impl NativeFixture {
    fn new() -> Self {
        let fixture = real_fixture::RealFixture::in_memory("native-");
        let path = fixture.path();
        let config = path.join("config.kdl");
        let config_dir = path.join("config-dir");
        let layout = path.join("layout.kdl");
        let cache = path.join("cache");
        let log = path.join("tmp").join(format!(
            "yinz-{}/yinz-log/yinz.log",
            nix::unistd::Uid::current()
        ));
        for dir in [
            path.join("home"),
            path.join("tmp"),
            path.join("data"),
            config_dir.clone(),
            cache.clone(),
        ] {
            fs::create_dir(dir).unwrap();
        }
        yinz_runtime::builtin_generation::install(&path.join("data")).unwrap();
        fs::write(&config, native_config(NATIVE_PADDING)).unwrap();
        fs::write(&layout, r#"layout { pane command="/bin/sh" { args "-c" "stty -echo; printf native-frame-marker; exec /bin/sh"; }; }"#).unwrap();
        Self {
            fixture,
            config,
            config_dir,
            layout,
            cache,
            log,
        }
    }

    fn command(&self) -> Command {
        let mut command = self.command_without_data_dir();
        command
            .arg("--data-dir")
            .arg(self.fixture.path().join("data"));
        command
    }

    /// A fixture client without `--data-dir`, which `--remote` refuses.
    fn command_without_data_dir(&self) -> Command {
        let mut command = self.isolated_command(env!("CARGO_BIN_EXE_yinz"));
        command
            .arg("--config")
            .arg(&self.config)
            .arg("--config-dir")
            .arg(&self.config_dir);
        command
    }

    fn isolated_command(&self, binary: impl AsRef<std::ffi::OsStr>) -> Command {
        let path = self.fixture.path();
        let mut command = Command::new(binary);
        self.fixture.inherit(&mut command);
        for key in ["YINZ", "YINZ_SESSION_NAME", "YINZ_PANE_ID", "YINZ_PANE_REF"] {
            command.env_remove(key);
        }
        command
            .env("TMPDIR", path.join("tmp"))
            .env("YINZ_SOCKET_DIR", self.fixture.socket_dir())
            .env("HOME", path.join("home"))
            .env("YINZ_TEST_CACHE_DIR", &self.cache)
            .env("SHELL", "/bin/sh")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // Every fixture client runs without a controlling terminal, as from a desktop launcher.
        // SAFETY: setsid is async-signal-safe and touches only the forked child.
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid()
                    .map(drop)
                    .map_err(std::io::Error::from)
            });
        }
        command
    }

    fn terminal(&self, session: &str, create: bool, recording: &Path) -> Command {
        let mut command = self.command();
        if create {
            command.arg("--layout").arg(&self.layout);
        }
        command
            .args(["terminal", session, "--record"])
            .arg(recording);
        if create {
            command.arg("--create");
        }
        command
    }

    fn headless_terminal(&self, session: &str, create: bool, recording: &Path) -> Command {
        let mut command = self.terminal(session, create, recording);
        command.arg("--headless");
        command
    }

    // Each fixture session has a single interactive client. Detach it once its
    // recording contains the expected output, including on a slow first attach.
    fn capture_until(
        &self,
        session: &str,
        command: &mut Command,
        path: &Path,
        what: &str,
        ready: impl Fn(&Recording) -> bool,
    ) -> Recording {
        let deadline = wait_deadline();
        let mut child = attach_by(deadline, command, path);
        let mut recording = Recording::default();
        while_running(
            child.child(),
            what,
            deadline.saturating_duration_since(Instant::now()),
            || {
                recording.read(path);
                ready(&recording).then_some(())
            },
        );
        let mut detach = self.command();
        detach.args(["--session", session, "action", "detach"]);
        assert_success(
            GuardedChild::spawn(&mut detach)
                .wait_with_output()
                .expect("detach native client"),
        );
        assert_success(
            child
                .wait_with_output()
                .expect("reap detached native client"),
        );
        recording.read(path);
        recording
    }

    fn action(&self, session: &str, args: &[&str]) {
        assert_success(
            self.command()
                .args(["--session", session, "action"])
                .args(args)
                .output()
                .unwrap(),
        );
    }

    fn log_text(&self) -> String {
        fs::read_to_string(&self.log).unwrap_or_default()
    }
}

fn assert_success(output: Output) {
    assert!(
        output.status.success(),
        "{}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// This file belongs to a separate process. Poll the actual recorded condition
/// within its lifetime and tolerate the final record being concurrently appended.
fn while_running<T>(
    child: &mut Child,
    what: &str,
    timeout: Duration,
    observe: impl FnMut() -> Option<T>,
) -> T {
    try_while_running(child, what, timeout, observe)
        .unwrap_or_else(|status| panic!("native client exited with {status} before {what}"))
}

/// [`while_running`], returning the status of a child that exits first.
fn try_while_running<T>(
    child: &mut Child,
    what: &str,
    timeout: Duration,
    mut observe: impl FnMut() -> Option<T>,
) -> Result<T, ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = observe() {
            return Ok(value);
        }
        if let Some(status) = child.try_wait().unwrap() {
            return Err(status);
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("timed out waiting for {what}");
        }
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn wait_deadline() -> Instant {
    Instant::now() + yinz_test_support::default_timeout()
}

/// Start a headless client and return once it records its first frame to `capture`. A client
/// that exits first must have missed a server, and is started again until `deadline`. Its
/// stderr goes to a file beside the capture, see [`stderr_beside`].
///
/// Use this for every client of a session that is already running.
fn attach_by(deadline: Instant, command: &mut Command, capture: &Path) -> GuardedChild {
    assert!(
        !capture.try_exists().unwrap(),
        "expected a fresh capture at {}",
        capture.display()
    );
    let stderr = stderr_beside(capture);
    with_every_server_responding(deadline, || {
        let mut child = GuardedChild::spawn(command.stderr(fs::File::create(&stderr).unwrap()));
        child.stderr = Some(stderr.clone());
        try_while_running(
            child.child(),
            "the first recorded frame",
            deadline.saturating_duration_since(Instant::now()),
            || capture.try_exists().unwrap().then_some(()),
        )
        .map_err(|status| {
            let stderr = fs::read_to_string(&stderr).unwrap();
            assert!(
                missed_server(&stderr),
                "native client exited with {status} before its first frame"
            );
            stderr
        })?;
        Ok(child)
    })
}

fn attach(command: &mut Command, capture: &Path) -> GuardedChild {
    attach_by(wait_deadline(), command, capture)
}

#[test]
fn attaching_again_after_a_missed_probe_waits_for_the_new_clients_frame() {
    let dir = tempfile::tempdir().unwrap();
    let stub = dir.path().join("client");
    yinz_test_support::write_warm_script(
        &stub,
        r#"
        if [ ! -e tried ]; then
            : > tried
            echo "$1" >&2
            exit 1
        fi
        echo ready > capture
        read -r answer && [ "$answer" = received ]
    "#,
    );
    for refusal in [
        "Session is not responding yet".to_owned(),
        yinz_cli::sessions::unresponsive_session_message("named"),
        "No local session at index 1".to_owned(),
    ] {
        let attempt = tempfile::tempdir_in(dir.path()).unwrap();
        let capture = attempt.path().join("capture");
        let mut command = Command::new(&stub);
        command
            .arg(refusal)
            .current_dir(attempt.path())
            .stdin(Stdio::piped());
        let mut child = attach(&mut command, &capture);
        assert!(capture.is_file());
        std::io::Write::write_all(&mut child.child().stdin.take().unwrap(), b"received\n").unwrap();
        assert_success(child.wait_with_output().unwrap());
        assert_eq!(fs::read(&capture).unwrap(), b"ready\n");
    }
}

fn stderr_beside(capture: &Path) -> PathBuf {
    capture.with_extension("stderr")
}

struct GuardedChild {
    child: Option<Child>,
    /// A file that receives the child's stderr, shown if the test fails while the child is held.
    stderr: Option<PathBuf>,
}

impl GuardedChild {
    fn spawn(command: &mut Command) -> Self {
        Self {
            child: Some(command.spawn().unwrap()),
            stderr: None,
        }
    }

    fn child(&mut self) -> &mut Child {
        self.child.as_mut().unwrap()
    }

    fn wait_with_output(mut self) -> std::io::Result<Output> {
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        while self.child().try_wait()?.is_none() {
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "fixture client did not exit",
                ));
            }
            std::thread::park_timeout(Duration::from_millis(10));
        }
        let mut output = self.child.take().unwrap().wait_with_output()?;
        if let Some(stderr) = &self.stderr {
            output.stderr = fs::read(stderr)?;
        }
        Ok(output)
    }
}

impl Drop for GuardedChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
            if let Some(stderr) = self.stderr.as_ref().filter(|_| std::thread::panicking()) {
                eprintln!(
                    "native client's stderr: {}",
                    fs::read_to_string(stderr).unwrap_or_default()
                );
            }
        }
    }
}

#[derive(Default)]
struct Recording {
    frames: Vec<FrameHeader>,
    geometry_records: Vec<(u64, GeometryRecord)>,
    state: Option<TerminalState>,
    applied_bytes: usize,
    /// Frames that moved rows instead of resending them.
    shifted_frames: usize,
}

impl Recording {
    fn read(&mut self, path: &Path) {
        let Ok(bytes) = fs::read(path) else { return };
        let mut rest = &bytes[self.applied_bytes..];
        while let Some(length) = rest.get(..4) {
            let length = u32::from_le_bytes(length.try_into().unwrap()) as usize;
            let Some(frame) = rest.get(4..4 + length) else {
                break;
            };
            let view = decode(frame).unwrap();
            let header = *view.header();
            if let Some(geometry) = view.geometry() {
                self.geometry_records.push((header.seq, geometry));
            }
            if !view.shifts().is_empty() {
                self.shifted_frames += 1;
            }
            let state = self
                .state
                .get_or_insert_with(|| TerminalState::new(header.rows.into(), header.cols.into()));
            state.apply_frame(frame).unwrap();
            assert!(self.frames.last().is_none_or(|last| last.seq < header.seq));
            self.frames.push(header);
            rest = &rest[4 + length..];
        }
        self.applied_bytes = bytes.len() - rest.len();
    }

    /// Each row's text and each cell's link, for comparing two reconstructions.
    fn cells(&self) -> Vec<(String, Vec<Option<String>>)> {
        let state = self.state.as_ref().unwrap();
        let screen = state.screen();
        (0..state.size().rows)
            .map(|row| {
                let cols = 0..state.size().cols;
                (
                    cols.clone().fold(String::new(), |mut text, col| {
                        screen.push_text_to(row, col, &mut text);
                        text
                    }),
                    cols.map(|col| screen.link_at(row, col).map(str::to_owned))
                        .collect(),
                )
            })
            .collect()
    }

    fn grid_and_marker(&self, marker: &str) -> Option<(u16, u16)> {
        let state = self.state.as_ref()?;
        let size = state.size();
        (0..size.rows)
            .any(|row| {
                let line: String = (0..size.cols)
                    .map(|col| state.screen().cell(row, col).character())
                    .collect();
                line.contains(marker)
            })
            .then_some((size.cols as u16, size.rows as u16))
    }
}

#[test]
fn native_headless_creates_and_reattaches_with_structured_content() {
    let fixture = NativeFixture::new();
    for (session, create, explicit) in [
        ("native-test", true, false),
        ("native-test", false, false),
        ("native-explicit", true, true),
    ] {
        let path = fixture
            .fixture
            .path()
            .join(format!("{session}-{create}.frames"));
        let mut command = fixture.headless_terminal(session, create, &path);
        if explicit {
            command.args(["--cols", "96", "--rows", "26"]);
        }
        if create && !explicit {
            // Layout asset preparation needs the same stack as the native startup worker.
            let argv: Vec<_> = std::iter::once(std::ffi::OsString::from("yinz"))
                .chain(command.get_args().map(std::ffi::OsStr::to_owned))
                .collect();
            std::thread::Builder::new()
                .stack_size(32 * 1024 * 1024)
                .spawn(move || {
                    let cli = yinz_cli::args::CliArgs::try_parse_invocation(argv).unwrap();
                    let (config, layout, options, _, _) =
                        yinz_cli::setup::Setup::native_connection_config(
                            &cli,
                            &yinz_runtime::RuntimePaths::from_process().unwrap(),
                        )
                        .unwrap();
                    let message = yinz_client::native_first_message(
                        &yinz_runtime::RuntimePaths::from_process().unwrap(),
                        &cli,
                        &options,
                        &config.env,
                        layout,
                        None,
                        None,
                        yinz_types::pane_size::Size {
                            rows: 40,
                            cols: 120,
                        },
                        true,
                        false,
                        false,
                        None,
                    );
                    let yinz_ipc::ipc::ClientToServerMsg::FirstClientConnected { cli_assets } =
                        message
                    else {
                        panic!("expected first client");
                    };
                    assert!(cli_assets.checked_native_layout);
                    assert!(!cli_assets.retains_source_on_switch);
                    let (_, layout) = yinz_config::cli_assets::load_config_and_layout(
                        &cli_assets,
                        &yinz_runtime::ConfigSearch::empty(),
                    )
                    .unwrap();
                    assert!(format!("{layout:?}").contains(CONTENT), "{layout:?}");
                })
                .unwrap()
                .join()
                .unwrap();
        }
        let size = if explicit { (96, 26) } else { (120, 40) };
        let recording = fixture.capture_until(session, &mut command, &path, CONTENT, |recording| {
            recording.grid_and_marker(CONTENT) == Some(size)
        });
        assert_eq!(recording.grid_and_marker(CONTENT), Some(size));
    }
}

#[test]
fn native_missing_session_retry_keeps_explicit_options() {
    let fixture = NativeFixture::new();
    let output = GuardedChild::spawn(fixture.command().args([
        "terminal",
        "--headless",
        "absent",
        "options",
        "--default-shell",
        "/path with spaces/sh",
    ]))
    .wait_with_output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("Session \"absent\" does not exist"),
        "{stderr}"
    );
    assert!(
        stderr.contains("add --create immediately after `terminal` in your original command"),
        "{stderr}"
    );
    assert!(!stderr.contains("/path with spaces/sh"), "{stderr}");
}

#[test]
fn native_theme_directory_recovery_distinguishes_files() {
    use std::os::unix::fs::symlink;
    let fixture = NativeFixture::new();
    let themes = fixture.fixture.path().join("custom-themes");
    let launch = |flags: &[&str], options: &[&str]| {
        let mut command = fixture.command();
        command
            .arg("terminal")
            .args(flags)
            .arg("--working-directory")
            .arg(fixture.fixture.path().join("absent-cwd"))
            .args(["--create", "demo", "options", "--theme-dir"])
            .arg(&themes)
            .args(options);
        let output = GuardedChild::spawn(&mut command)
            .wait_with_output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        stderr
    };
    let assert_remedy = |path: &Path, options: &[&str], remedy: &str, wrong: &str| {
        // A bounded graphical launch checks window settings before opening the display.
        for flags in [&["--duration-secs", "1"][..], &["--headless"]] {
            let stderr = launch(flags, options);
            assert!(
                stderr.contains(path.to_str().unwrap()) && stderr.contains(remedy),
                "{stderr}"
            );
            assert!(!stderr.contains(wrong), "{stderr}");
        }
    };
    let directory = "Select or create a readable theme directory";
    let file = "Restore a readable regular file";
    assert_remedy(&themes, &[], directory, file);
    fs::write(&themes, "").unwrap();
    assert_remedy(&themes, &[], directory, file);
    fs::remove_file(&themes).unwrap();
    fs::create_dir(&themes).unwrap();
    let theme = themes.join("missing.kdl");
    symlink("absent", &theme).unwrap();
    // A selected theme stops the launch.
    assert_remedy(&theme, &["--theme", "missing"], file, directory);
    // Any other file is only logged.
    let stderr = launch(&["--headless"], &[]);
    assert!(
        stderr.contains("resolve native working directory"),
        "{stderr}"
    );
    assert!(
        !stderr.contains(theme.to_str().unwrap()) && !stderr.contains(file),
        "{stderr}"
    );
    let log = fs::read_to_string(&fixture.log).unwrap();
    assert!(log.contains(theme.to_str().unwrap()), "{log}");
    fs::remove_file(&theme).unwrap();
    assert!(launch(&["--headless"], &[]).contains("resolve native working directory"));
}

#[test]
fn native_override_parse_error_is_reported_before_startup() {
    let fixture = NativeFixture::new();
    let output = GuardedChild::spawn(fixture.command().args([
        "terminal",
        "--create",
        "demo",
        "options",
        "--pane-frames",
        "flase",
    ]))
    .wait_with_output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("--pane-frames") && stderr.contains("false"),
        "{stderr}"
    );
    assert!(!fixture.log.try_exists().unwrap());
}

#[test]
fn native_override_error_uses_startup_window_policy() {
    use std::os::unix::ffi::OsStrExt;

    for (flags, expects_window) in [
        (&["--headless"][..], false),
        (&["--duration-secs", "1"][..], false),
        // Without a Linux display, an attempted error window logs its failure
        // and returns the original diagnostic.
        #[cfg(target_os = "linux")]
        (&[][..], true),
    ] {
        let fixture = NativeFixture::new();
        fs::write(&fixture.config, "terminal { initial_rows 1001; }").unwrap();
        let mut command = fixture.command();
        command
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("XDG_RUNTIME_DIR")
            .arg("terminal")
            .args(flags)
            .args(["--create", "demo", "options", "--default-shell"])
            .arg(std::ffi::OsStr::from_bytes(b"/invalid/\xff"));
        let output = GuardedChild::spawn(&mut command)
            .wait_with_output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{stderr}");
        assert!(
            stderr.contains("--default-shell requires a UTF-8 path"),
            "{stderr}"
        );
        let log = fixture.log_text();
        assert_eq!(
            log.contains("could not open the startup error window"),
            expects_window,
            "{log}"
        );
        let socket = fixture
            .fixture
            .socket_dir()
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
            .join("demo");
        assert!(!socket.try_exists().unwrap());
    }
}

#[test]
fn native_headless_session_options_override_layout_shell() {
    let fixture = NativeFixture::new();
    let root = fixture.fixture.path();
    // Exercise KDL escaping even when the test run parent has a simple name.
    let shells = [root.join("a\""), root.join("b\""), root.join("c")];
    const MARKER: &str = "explicit-shell-ran";
    for (shell, marker) in shells
        .iter()
        .zip(["config-shell-ran", "layout-shell-ran", MARKER])
    {
        yinz_test_support::write_warm_script(
            shell,
            &format!("printf '%s\\n' {marker}\nexec /bin/sh"),
        );
    }
    fs::write(
        &fixture.config,
        format!(
            "{}default_shell {}\n",
            native_config(NATIVE_PADDING),
            kdl::KdlValue::from(shells[0].to_str().unwrap())
        ),
    )
    .unwrap();
    fs::write(
        &fixture.layout,
        format!(
            "default_shell {}\nlayout {{ pane; }}",
            kdl::KdlValue::from(shells[1].to_str().unwrap())
        ),
    )
    .unwrap();
    let path = root.join("shell.frames");
    let mut command = fixture.headless_terminal("demo", true, &path);
    command.args(["options", "--default-shell"]).arg(&shells[2]);
    fixture.capture_until("demo", &mut command, &path, MARKER, |recording| {
        recording.grid_and_marker(MARKER).is_some()
    });
}

#[test]
fn native_sessions_describe_their_terminal_to_panes() {
    let fixture = NativeFixture::new();
    let root = fixture.fixture.path();
    yinz_test_support::install_terminfo(&root.join("home/.terminfo"), "xterm-kitty");
    fs::write(
        &fixture.layout,
        r#"layout { pane command="/bin/sh" { args "-c" "printf \"pane-term=%s/%s.\" \"$TERM\" \"$COLORTERM\"; exec cat"; }; }"#,
    )
    .unwrap();
    // The unnamed session comes first: with another one running, the window would attach to it.
    for (index, (name, inherited, configured, expected)) in [
        (None, None, None, "pane-term=xterm-kitty/truecolor."),
        (
            Some("unset"),
            None,
            None,
            "pane-term=xterm-kitty/truecolor.",
        ),
        (
            Some("inherited"),
            Some("vt100"),
            None,
            "pane-term=xterm-kitty/truecolor.",
        ),
        (
            Some("configured"),
            None,
            Some("screen"),
            "pane-term=screen/truecolor.",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(term) = configured {
            let config = native_config(NATIVE_PADDING);
            fs::write(
                &fixture.config,
                format!("{config}\nenv {{ TERM {term:?}; }}\n"),
            )
            .unwrap();
        }
        let path = root.join(format!("term-{index}.frames"));
        let mut command = fixture.command();
        command.env_remove("TERM").env_remove("COLORTERM");
        if let Some(term) = inherited {
            command.env("TERM", term);
        }
        command.arg("--layout").arg(&fixture.layout).arg("terminal");
        if let Some(name) = name {
            command.args([name, "--create"]);
        }
        command.args(["--headless", "--record"]).arg(&path);
        let mut child = GuardedChild::spawn(command.stderr(Stdio::inherit()));
        let mut recording = Recording::default();
        while_running(
            child.child(),
            &format!("{name:?}: {expected}"),
            yinz_test_support::default_timeout(),
            || {
                recording.read(&path);
                recording.grid_and_marker(expected)
            },
        );
    }
}

#[test]
fn native_scroll_reconstructs_from_shifts() {
    const MARKER: &str = "native-scroll-marker";
    let fixture = NativeFixture::new();
    // One line at a time, so renders see fewer new lines than the pane has rows and can move
    // the others; a link scrolls along with them.
    fs::write(
        &fixture.layout,
        r#"layout { pane command="/bin/sh" { args "-c" "stty -echo; i=0; while [ $i -lt 60 ]; do printf 'scroll line %s \\033]8;;https://example.com/%s\\033\\\\link\\033]8;;\\033\\\\\\n' $i $i; i=$((i+1)); sleep 0.05; done; printf native-scroll-marker; exec /bin/sh"; }; }"#,
    )
    .unwrap();
    let session = "native-scroll";
    let path = fixture.fixture.path().join("scroll.frames");
    let scrolled = fixture.capture_until(
        session,
        &mut fixture.headless_terminal(session, true, &path),
        &path,
        MARKER,
        |recording| recording.grid_and_marker(MARKER).is_some(),
    );
    assert!(
        scrolled.shifted_frames > 0,
        "the recording should move rows: {} frames",
        scrolled.frames.len()
    );
    let path = fixture.fixture.path().join("reattached.frames");
    let reattached = fixture.capture_until(
        session,
        &mut fixture.headless_terminal(session, false, &path),
        &path,
        MARKER,
        |recording| recording.grid_and_marker(MARKER).is_some(),
    );
    assert!(reattached.frames[0].full_repaint());
    let cells = scrolled.cells();
    assert!(
        cells.iter().any(|(_, links)| links
            .iter()
            .flatten()
            .any(|uri| uri.starts_with("https://example.com/"))),
        "scrolled links reach the viewer"
    );
    assert_eq!(cells, reattached.cells());
}

#[test]
fn native_startup_layout_error_and_explicit_size_retry() {
    let fixture = NativeFixture::new();
    fs::write(
        &fixture.config,
        "detachable_panes false\nload_plugins clear-defaults=true\nterminal { initial_rows 60; }\n",
    )
    .unwrap();
    fs::write(
        &fixture.layout,
        r#"layout {
        pane size=45 command="/bin/sh" { args "-c" "printf native-frame-marker; exec /bin/sh"; }
        pane;
    }"#,
    )
    .unwrap();
    let path = fixture.fixture.path().join("opening.frames");
    let failed = fixture
        .terminal("bad-opening", true, &path)
        // Bound an unexpected successful attach beyond the client's opening timeout.
        .args(["--headless", "--duration-secs", "30"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert_eq!(failed.status.code(), Some(1), "{stderr}");
    for expected in [
        "120 columns by 40 rows",
        "Not enough room for panes",
        "--rows or --cols",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    assert!(
        !path.try_exists().unwrap(),
        "a layout failure before the first repaint must leave the capture path untouched"
    );

    let recording = fixture.capture_until(
        "good-opening",
        fixture
            .headless_terminal("good-opening", true, &path)
            .args(["--rows", "60"]),
        &path,
        CONTENT,
        |recording| recording.grid_and_marker(CONTENT) == Some((120, 60)),
    );
    assert_eq!(recording.grid_and_marker(CONTENT), Some((120, 60)));

    // A failed tab alongside a usable one stays recoverable.
    fs::write(
        &fixture.layout,
        r#"layout {
        tab name="failed" { pane size=45; pane; }
        tab name="working" focus=true {
            pane command="/bin/sh" { args "-c" "printf native-frame-marker; exec /bin/sh"; }
        }
    }"#,
    )
    .unwrap();
    let path = fixture.fixture.path().join("partial.frames");
    let recording = fixture.capture_until(
        "partial-opening",
        &mut fixture.headless_terminal("partial-opening", true, &path),
        &path,
        CONTENT,
        |recording| recording.grid_and_marker(CONTENT) == Some((120, 40)),
    );
    assert_eq!(recording.grid_and_marker(CONTENT), Some((120, 40)));
}

#[test]
fn graphical_capture_create_rejects_invalid_destination_before_session_startup() {
    let fixture = NativeFixture::new();
    let root = fixture.fixture.path();
    let session = "invalid-recording";
    let socket = fixture
        .fixture
        .socket_dir()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join(session);
    for path in [root.to_owned(), root.join("missing/capture.frames")] {
        let output = fixture
            .terminal(session, true, &path)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("XDG_RUNTIME_DIR")
            .arg("--duration-secs")
            .arg("1")
            .output()
            .unwrap();
        let message = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{message}");
        assert!(
            message.contains(&format!(
                "cannot record native frames to {}",
                path.display()
            )),
            "{message}"
        );
        assert!(!socket.try_exists().unwrap());
    }
    assert!(!root.join("missing").try_exists().unwrap());
}

#[test]
fn native_startup_reports_config_source_location() {
    let fixture = NativeFixture::new();
    let path = fixture.fixture.path().join("diagnostic.frames");
    for axis in ["initial_rows", "initial_columns"] {
        for (nodes, detail) in [
            (
                format!("// café\r\nterminal {{\r\n {axis} 1001\r\n}}"),
                "between 2 and 1000",
            ),
            (
                format!("terminal {{\n // quoted\n {axis} \"80\"\n}}"),
                "between 2 and 1000",
            ),
            (
                format!("terminal {{\n {axis} 80\n {axis} 90\n}}"),
                "duplicate terminal setting",
            ),
        ] {
            fs::write(&fixture.config, nodes).unwrap();
            // A bounded graphical command reports invalid configuration before opening a
            // display, and never waits on the startup error window.
            for headless in [false, true] {
                let mut command = fixture.terminal("bad-config", true, &path);
                if headless {
                    command.arg("--headless");
                } else {
                    command.args(["--duration-secs", "30"]);
                }
                let failed = command.output().unwrap();
                let stderr = String::from_utf8_lossy(&failed.stderr);
                assert_eq!(failed.status.code(), Some(1), "{stderr}");
                assert!(
                    stderr.contains(&format!("{}:3:", fixture.config.display())),
                    "{stderr}"
                );
                assert!(stderr.contains(axis) && stderr.contains(detail), "{stderr}");
            }
        }
    }
    fs::write(&fixture.config, "detachable_panes false\nload_plugins clear-defaults=true\nterminal { initial_columns 100; initial_rows 30; }\n").unwrap();
    let drop_ins = fixture.config_dir.join("config.d");
    fs::create_dir(&drop_ins).unwrap();
    let invalid = drop_ins.join("90-invalid.kdl");
    fs::write(
        &invalid,
        "// café\r\nterminal {\r\n initial_columns 1001\r\n initial_rows 60\r\n}\r\n",
    )
    .unwrap();
    let recording = fixture.capture_until(
        "skip-drop-in",
        &mut fixture.headless_terminal("skip-drop-in", true, &path),
        &path,
        "the session started without the invalid drop-in",
        |recording| recording.grid_and_marker(CONTENT).is_some(),
    );
    let log = fixture.log_text();
    assert!(
        log.contains(&format!(
            "Skipping config drop-in {}:3: terminal initial_columns",
            invalid.display()
        )),
        "{log}"
    );
    let loaded = yinz_config::config::Config::load(
        Some(&fixture.config),
        Some(&fixture.config_dir),
        false,
        &yinz_runtime::ConfigSearch::empty(),
    )
    .unwrap();
    assert_eq!(
        (
            loaded.terminal.initial_columns,
            loaded.terminal.initial_rows
        ),
        (Some(100), Some(30))
    );
    assert_eq!(recording.grid_and_marker(CONTENT), Some((120, 40)));
}

#[test]
fn native_startup_axes_save_preserves_live_frame() {
    let fixture = NativeFixture::new();
    let path = fixture.fixture.path().join("live.frames");
    let session = "live-frame";
    let mut child = fixture
        .terminal(session, true, &path)
        // The test ends the session itself. The duration only bounds a stuck client, below
        // nextest's 60 s kill, so a slow config reload under load still finishes.
        .args(["--headless", "--duration-secs", "55"])
        .spawn()
        .unwrap();
    let mut recording = Recording::default();
    while_running(
        &mut child,
        "initial pane marker",
        yinz_test_support::default_timeout(),
        || {
            recording.read(&path);
            recording.grid_and_marker(CONTENT)
        },
    );
    let baseline = recording.frames.len();
    let geometry = recording.state.as_ref().unwrap().geometry().clone();
    let baseline_seq = recording.frames[baseline - 1].seq;
    let log_marker = "native recording received ConfigFileUpdated";
    let notifications = || fixture.log_text().matches(log_marker).count();

    let overlay = fixture.config_dir.join("config.d");
    fs::create_dir(&overlay).unwrap();
    fs::write(
        overlay.join("10-axes.kdl"),
        "terminal { initial_columns 102; }",
    )
    .unwrap();
    while_running(
        &mut child,
        "watched axes edit notification",
        yinz_test_support::default_timeout(),
        || (notifications() > 0).then_some(()),
    );
    let original = fs::read_to_string(&fixture.config).unwrap();
    fs::write(
        &fixture.config,
        "// invalid edit\nterminal {\n initial_rows 1001\n}",
    )
    .unwrap();
    while_running(
        &mut child,
        "watcher to diagnose invalid startup axis",
        yinz_test_support::default_timeout(),
        || {
            fixture
                .log_text()
                .contains(&format!(
                    "{}:3: terminal initial_rows",
                    fixture.config.display()
                ))
                .then_some(())
        },
    );
    fs::write(&fixture.config, original).unwrap();
    let before_saved = notifications();
    fixture.action(
        session,
        &[
            "reconfigure",
            "--write",
            "--kdl",
            "terminal { initial_rows 32; }",
        ],
    );
    while_running(
        &mut child,
        "managed axes save notification",
        yinz_test_support::default_timeout(),
        || (notifications() > before_saved).then_some(()),
    );
    fixture.action(
        session,
        &["write-chars", "printf '\\npost-save-%s\\n' marker\n"],
    );
    assert_eq!(
        while_running(
            &mut child,
            "post-save pane marker",
            yinz_test_support::default_timeout(),
            || {
                recording.read(&path);
                recording.grid_and_marker("post-save-marker")
            }
        ),
        (120, 40)
    );
    assert_eq!(recording.grid_and_marker(CONTENT), Some((120, 40)));
    assert_eq!(recording.state.as_ref().unwrap().geometry(), &geometry);
    for (seq, record) in &recording.geometry_records {
        if *seq > baseline_seq {
            assert_eq!(
                record, &geometry,
                "startup axes save changed pixel geometry in frame {seq}"
            );
        }
    }
    for header in &recording.frames[baseline..] {
        assert!(
            !header.clear(),
            "startup axes save caused a clear frame: {header:?}"
        );
        assert_eq!((header.cols, header.rows), (120, 40));
    }
    assert_success(
        fixture
            .command()
            .args(["kill-session", session])
            .output()
            .unwrap(),
    );
    assert_success(child.wait_with_output().unwrap());
}

/// Asymmetric, balanced padding so the exact-fit startup cases exercise the
/// per-side axis sums and the balanced origin.
const NATIVE_PADDING: &str = "padding 4; padding_left 6; padding_top 3; padding_balance true;";
/// The windowed case rewrites the config to this mid-run. The grid stays the
/// same (the top shrinks by less than a cell), so only the origin moves.
const RELOADED_PADDING: &str = "padding 4; padding_left 6; padding_top 1; padding_balance false;";

fn native_config(padding: &str) -> String {
    format!(
        "detachable_panes false\nload_plugins clear-defaults=true\nterminal {{ {padding} initial_columns 100; initial_rows 30; system_fonts false; }}\n"
    )
}

#[derive(Debug, serde::Deserialize)]
struct WindowObservation {
    backend: String,
    x11_id: Option<String>,
    output: bool,
    scale: f64,
    width: u32,
    height: u32,
    cell_width: u32,
    cell_height: u32,
    padding_left: u32,
    padding_top: u32,
    padding_right: u32,
    padding_bottom: u32,
    padding_balance: bool,
    origin_x: i32,
    origin_y: i32,
    cols: u16,
    rows: u16,
    maximized: bool,
    fullscreen: bool,
}

impl WindowObservation {
    fn mode_applied(&self, mode: &str, x11_state: Option<&str>) -> Option<bool> {
        let (maximized, fullscreen) = match self.backend.as_str() {
            "wayland" => (self.maximized, self.fullscreen),
            "x11" => {
                let state = x11_state?;
                (
                    state.contains("_NET_WM_STATE_MAXIMIZED_VERT")
                        && state.contains("_NET_WM_STATE_MAXIMIZED_HORZ"),
                    state.contains("_NET_WM_STATE_FULLSCREEN"),
                )
            },
            _ => return None,
        };
        Some(match mode {
            "maximized" => maximized && !fullscreen,
            "fullscreen" => fullscreen,
            _ => !maximized && !fullscreen,
        })
    }

    /// Columns are always centred inside the padding. Balancing centres the rows too.
    fn fit(&self) -> ((u16, u16), (i32, i32)) {
        let room_x = self
            .width
            .saturating_sub(self.padding_left + self.padding_right);
        let room_y = self
            .height
            .saturating_sub(self.padding_top + self.padding_bottom);
        let cols = (room_x / self.cell_width).clamp(1, 4096);
        let rows = (room_y / self.cell_height).clamp(1, 4096);
        let x = self.padding_left + room_x.saturating_sub(cols * self.cell_width) / 2;
        let mut y = self.padding_top;
        if self.padding_balance {
            y += room_y.saturating_sub(rows * self.cell_height) / 2;
        }
        ((cols as u16, rows as u16), (x as i32, y as i32))
    }

    fn physical(&self, logical: f64) -> u32 {
        (logical * self.scale).round() as u32
    }

    fn has_settled_content(&self, recording: &Recording) -> bool {
        recording.grid_and_marker(CONTENT) == Some((self.cols, self.rows))
    }

    fn has_observed_scale(&self) -> bool {
        // Wayland can deliver the surface scale before assigning a wl_output.
        // Winit starts at 1×, so only a non-default scale is conclusive without an output.
        self.output || (self.backend == "wayland" && self.scale != 1.0)
    }

    fn expected_grid(&self, mode: &str) -> (u16, u16) {
        if mode == "remember" {
            let saved = 800.0;
            let physical = if self.backend == "wayland" {
                // Whole logical pixels, preferring the smaller of equal physical distances.
                let logical = saved / self.scale;
                let lower = (logical.floor() * self.scale).round();
                let upper = (logical.ceil() * self.scale).round();
                if saved - lower <= upper - saved {
                    lower
                } else {
                    upper
                }
            } else {
                saved
            };
            (
                ((physical as u32).saturating_sub(self.padding_left + self.padding_right)
                    / self.cell_width) as u16,
                30,
            )
        } else {
            (100, 30)
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires headless sway"]
fn native_wayland_monitor_refresh() {
    let desktop = desktop_fixture::Desktop::sway_with_config(
        "refresh",
        "output * mode --custom 1280x720@144Hz",
    );
    let fixture = NativeFixture::new();
    let path = fixture.fixture.path().join("refresh.frames");
    let mut command = fixture.terminal("refresh", true, &path);
    command
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("XDG_RUNTIME_DIR", &desktop.runtime)
        .env("WAYLAND_DISPLAY", desktop.socket());
    fixture.capture_until(
        "refresh",
        &mut command,
        &path,
        "a mapped Wayland frame",
        |recording| {
            if recording.grid_and_marker(CONTENT).is_none() {
                return false;
            }
            let Some(observation) = fixture.log_text().lines().rev().find_map(|line| {
                let (_, json) = line.split_once("native window observation ")?;
                serde_json::from_str::<serde_json::Value>(json.trim()).ok()
            }) else {
                return false;
            };
            assert_eq!(observation["backend"], "wayland");
            if observation["output"] != true {
                return false;
            }
            eprintln!("Mapped Wayland frame: {observation}");
            assert_eq!(observation["wayland_refresh_millihertz"], 144_000);
            assert_eq!(observation["pacer_interval_ns"], 6_944_444);
            true
        },
    );
}

#[test]
#[ignore = "requires a graphical desktop"]
fn native_graphical_startup_fits_configured_grid() {
    let mut outcomes = Vec::new();
    for mode in ["windowed", "remember", "maximized", "fullscreen"] {
        let fixture = NativeFixture::new();
        let path = fixture.fixture.path().join("desktop.frames");
        let mut command = fixture.terminal(mode, true, &path);
        command.args(["--startup-mode", mode, "--duration-secs", "5"]);
        if mode == "remember" {
            fs::write(
                fixture.cache.join("native-terminal-window.json"),
                "[800,600]",
            )
            .unwrap();
            command.args(["--rows", "30"]);
        }
        // Protocol logging can fill a pipe while we observe the running window.
        let stderr_path = fixture.fixture.path().join("desktop.stderr");
        command.stderr(fs::File::create(&stderr_path).unwrap());
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut recording = Recording::default();
        let mut x11_state = None;
        // Windowed: once the configured grid settles, rewrite the config and
        // expect the reload to move the origin without changing the grid.
        let mut reloaded = false;
        let read_observation = || {
            fixture.log_text().lines().rev().find_map(|line| {
                let (_, json) = line.split_once("native window observation ")?;
                serde_json::from_str::<WindowObservation>(json.trim()).ok()
            })
        };
        // An applied configure can follow an otherwise usable provisional grid.
        // X11 state must be read while the window still exists.
        while child.try_wait().unwrap().is_none() {
            if Instant::now() >= deadline {
                child.kill().unwrap();
                break;
            }
            recording.read(&path);
            if mode == "windowed"
                && !reloaded
                && let Some(observation) = read_observation()
                && observation.has_settled_content(&recording)
                && observation.padding_balance
            {
                fs::write(&fixture.config, native_config(RELOADED_PADDING)).unwrap();
                reloaded = true;
            }
            if let Some(observation) = read_observation()
                && observation.has_settled_content(&recording)
                && let Some(id) = observation.x11_id.as_ref()
                && let Ok(output) = Command::new("xprop")
                    .args(["-id", id, "_NET_WM_STATE"])
                    .output()
                && output.status.success()
            {
                x11_state = Some(String::from_utf8_lossy(&output.stdout).into_owned());
            }
            std::thread::park_timeout(Duration::from_millis(20));
        }
        let mut result = child.wait_with_output().unwrap();
        result.stderr = fs::read(stderr_path).unwrap();
        if std::env::var_os("WAYLAND_DEBUG").is_some() {
            for line in String::from_utf8_lossy(&result.stderr)
                .lines()
                .filter(|line| {
                    line.contains(".preferred_scale")
                        || line.contains(".set_maximized")
                        || line.contains(".set_fullscreen")
                        || line.contains(".wm_capabilities")
                })
            {
                eprintln!("{mode}: {line}");
            }
        }
        assert_success(result);
        recording.read(&path);
        let opening = recording
            .frames
            .first()
            .map(|header| (header.cols, header.rows));
        assert_eq!(
            opening,
            Some((120, if mode == "remember" { 30 } else { 40 })),
            "{mode} provisional grid"
        );
        let Some(observation) = read_observation() else {
            outcomes.push(format!(
                "{mode}: no window observation, pane grid={:?}",
                recording.grid_and_marker(CONTENT)
            ));
            continue;
        };
        let applied = observation.mode_applied(mode, x11_state.as_deref());
        let observed = (observation.cols, observation.rows);
        if !observation.has_settled_content(&recording) {
            outcomes.push(format!(
                "{mode}: no settled pane content matching {observation:?}, pane grid={:?}",
                recording.grid_and_marker(CONTENT)
            ));
            continue;
        }
        let (fitted, origin) = observation.fit();
        assert_eq!(observed, fitted, "{mode}: {observation:?}");
        assert_eq!(
            (observation.origin_x, observation.origin_y),
            origin,
            "{mode}: {observation:?}"
        );
        // Each side is rounded on its own at the observed scale.
        let (top, balance) = if reloaded { (1.0, false) } else { (3.0, true) };
        let sides = (
            observation.physical(6.0),
            observation.physical(top),
            observation.physical(4.0),
            observation.physical(4.0),
        );
        if (
            observation.padding_left,
            observation.padding_top,
            observation.padding_right,
            observation.padding_bottom,
            observation.padding_balance,
        ) != (sides.0, sides.1, sides.2, sides.3, balance)
        {
            outcomes.push(format!(
                "{mode}: padding {observation:?} does not match {sides:?} balance={balance} (reloaded={reloaded})"
            ));
            continue;
        }
        if mode == "windowed" && !reloaded {
            outcomes.push(format!(
                "{mode}: the grid never settled, so reload was not exercised"
            ));
            continue;
        }
        let exact_requested = std::env::var_os("YINZ_NATIVE_TEST_FLOATING").is_some();
        let exact_case = matches!(mode, "windowed" | "remember");
        let expected = observation.expected_grid(mode);
        eprintln!("{mode}: {observation:?}, applied mode={applied:?}, expected={expected:?}");
        if exact_requested
            && (!observation.has_observed_scale()
                || applied == Some(false)
                || (exact_case && applied == Some(true) && observed != expected))
        {
            outcomes.push(format!(
                "{mode}: applied={applied:?}, settled={observed:?}, expected={expected:?}"
            ));
        } else if !observation.has_observed_scale() {
            eprintln!("{mode}: output scale unverified");
        } else if applied == Some(false) {
            eprintln!("{mode}: desktop did not apply the requested mode");
        } else if applied.is_none() {
            eprintln!("{mode}: applied mode needs independent desktop confirmation");
        } else if exact_case && (!exact_requested || observed != expected) {
            eprintln!("{mode}: grant observed, exact floating fit unverified");
        }
    }
    assert!(outcomes.is_empty(), "{}", outcomes.join("\n"));
}

/// Native terminal blur diagnostics in the log, from the message on.
fn blur_diagnostics(log: &str) -> Vec<String> {
    log.lines()
        .filter_map(|line| {
            let start = line
                .find("terminal blur was requested")
                .or_else(|| line.find("terminal blur is requested"))?;
            Some(line[start..].to_owned())
        })
        .collect()
}

/// Runs the real terminal on each available backend with `blur true` at
/// opacity 1 and 0.6, toggles blur through saved reloads and prints the
/// recorded outcome. Each reload also changes `padding`, so the window
/// observation shows when it applied, including when blur logs nothing.
#[test]
#[ignore = "requires a graphical desktop"]
fn native_graphical_blur_reports_platform_outcome() {
    let mut backends = Vec::new();
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        backends.push("wayland");
    }
    if std::env::var_os("DISPLAY").is_some() {
        backends.push("x11");
    }
    assert!(!backends.is_empty(), "set WAYLAND_DISPLAY or DISPLAY");
    let mut records = Vec::new();
    for backend in backends {
        for opacity in ["1", "0.6"] {
            let fixture = NativeFixture::new();
            let config = |blur: bool, padding: u32| {
                format!(
                    "detachable_panes false\nload_plugins clear-defaults=true\nterminal {{ \
                     initial_columns 100; initial_rows 30; system_fonts false; \
                     opacity {opacity}; blur {blur}; padding {padding}; }}\n"
                )
            };
            fs::write(&fixture.config, config(true, 0)).unwrap();
            let session = format!("blur-{backend}-{}", opacity.replace('.', ""));
            let path = fixture.fixture.path().join("blur.frames");
            let mut command = fixture.terminal(&session, true, &path);
            command.args(["--duration-secs", "60"]);
            if backend == "x11" {
                command.env_remove("WAYLAND_DISPLAY");
            }
            let stderr_path = fixture.fixture.path().join("blur.stderr");
            command.stderr(fs::File::create(&stderr_path).unwrap());
            let mut child = command.spawn().unwrap();
            let timeout = yinz_test_support::default_timeout();
            let observation = || {
                fixture.log_text().lines().rev().find_map(|line| {
                    let (_, json) = line.split_once("native window observation ")?;
                    serde_json::from_str::<WindowObservation>(json.trim()).ok()
                })
            };
            let label = format!("{backend} opacity {opacity}");
            let started = while_running(&mut child, "a window observation", timeout, observation);
            assert_eq!(started.backend, backend, "{label}");
            let first = while_running(&mut child, "a blur diagnostic", timeout, || {
                blur_diagnostics(&fixture.log_text()).first().cloned()
            });
            if backend == "x11" {
                assert!(first.contains("X11 backend"), "{label}: {first}");
            } else {
                assert!(
                    first.contains("does not offer org_kde_kwin_blur_manager")
                        || first.contains("through org_kde_kwin_blur_manager")
                        || first.contains("unknown"),
                    "{label}: {first}"
                );
            }
            // Unchanged blur, then disabled, then enabled again.
            for (step, blur, padding, expected) in [
                ("an unchanged reload", true, 2, 1),
                ("disabling", false, 4, 1),
                ("re-enabling", true, 6, 2),
            ] {
                fs::write(&fixture.config, config(blur, padding)).unwrap();
                let physical = started.physical(f64::from(padding));
                while_running(&mut child, &format!("{label}: {step}"), timeout, || {
                    observation()
                        .filter(|observed| observed.padding_left == physical)
                        .filter(|_| blur_diagnostics(&fixture.log_text()).len() >= expected)
                });
                let diagnostics = blur_diagnostics(&fixture.log_text());
                assert_eq!(
                    diagnostics.len(),
                    expected,
                    "{label}: {step}: {diagnostics:?}"
                );
            }
            let diagnostics = blur_diagnostics(&fixture.log_text());
            assert_eq!(diagnostics[1], first, "{label}: the same outcome again");
            fixture.action(&session, &["detach"]);
            let mut result = child.wait_with_output().unwrap();
            result.stderr = fs::read(stderr_path).unwrap();
            assert_success(result);
            records.push(format!("{label}: {first}"));
        }
    }
    for record in records {
        eprintln!("blur outcome: {record}");
    }
}

#[test]
fn native_graphical_observation_requires_settled_content_and_mode() {
    use yinz_types::structured_render::{FrameBuilder, WireCell};
    let mut recording = Recording::default();
    let mut state = TerminalState::new(40, 120);
    let mut first = FrameBuilder::new(120, 40, 1);
    let line: Vec<_> = CONTENT
        .chars()
        .map(|ch| WireCell {
            ch: ch as u32,
            ..WireCell::BLANK
        })
        .collect();
    first.push_row(0, 0, &line);
    state.apply_frame(&first.finish()).unwrap();
    recording.state = Some(state);
    let mut observed = WindowObservation {
        backend: "wayland".into(),
        x11_id: None,
        output: true,
        scale: 2.0,
        width: 1616,
        height: 1216,
        cell_width: 16,
        cell_height: 40,
        padding_left: 12,
        padding_top: 6,
        padding_right: 8,
        padding_bottom: 8,
        padding_balance: true,
        origin_x: 12,
        origin_y: 6,
        cols: 100,
        rows: 30,
        maximized: false,
        fullscreen: false,
    };
    // 1625 - 20 = 1605 leaves 5 pixels after 100 cells; 1219 - 14 = 1205 leaves 5
    // after 30 rows. Balancing puts 2 before the grid and 3 after on each axis.
    observed.width = 1625;
    observed.height = 1219;
    assert_eq!(observed.fit(), ((100, 30), (14, 8)));
    assert_eq!(observed.expected_grid("windowed"), (100, 30));
    // Remember: 800 physical at 2x, less left + right, in 16px cells.
    assert_eq!(observed.expected_grid("remember"), ((800 - 20) / 16, 30));
    observed.padding_balance = false;
    assert_eq!(observed.fit(), ((100, 30), (14, 6)));
    assert_eq!(observed.physical(3.0), 6);
    observed.padding_balance = true;
    observed.width = 1616;
    observed.height = 1216;
    assert!(!observed.has_settled_content(&recording));
    let mut settled = FrameBuilder::new(100, 30, 2);
    settled.set_full_repaint(true);
    settled.set_clear(true);
    recording
        .state
        .as_mut()
        .unwrap()
        .apply_frame(&settled.finish())
        .unwrap();
    assert!(!observed.has_settled_content(&recording));
    let mut settled = FrameBuilder::new(100, 30, 3);
    settled.push_row(0, 0, &line);
    recording
        .state
        .as_mut()
        .unwrap()
        .apply_frame(&settled.finish())
        .unwrap();
    assert!(observed.has_settled_content(&recording));
    observed.output = false;
    assert!(observed.has_observed_scale());
    observed.scale = 1.0;
    assert!(!observed.has_observed_scale());
    observed.output = true;
    assert!(observed.has_observed_scale());
    assert_eq!(observed.mode_applied("maximized", None), Some(false));
    observed.maximized = true;
    assert_eq!(observed.mode_applied("maximized", None), Some(true));
    assert_eq!(observed.mode_applied("fullscreen", None), Some(false));
    observed.backend = "x11".into();
    assert_eq!(observed.mode_applied("fullscreen", None), None);
    assert_eq!(
        observed.mode_applied("fullscreen", Some("_NET_WM_STATE_FULLSCREEN")),
        Some(true)
    );
}

#[cfg(feature = "native-terminal")]
fn native_startup_with_config(
    dir: &std::path::Path,
    config: &std::path::Path,
) -> std::process::Output {
    use std::time::{Duration, Instant};

    let mut child = Command::new(env!("CARGO_BIN_EXE_yinz"))
        .env("HOME", dir)
        .env("TMPDIR", dir)
        .env("YINZ_TEST_CACHE_DIR", dir.join("cache"))
        .env("YINZ_SOCKET_DIR", dir)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("XDG_RUNTIME_DIR")
        .env_remove("DISPLAY")
        .arg("--config")
        .arg(config)
        .arg("--config-dir")
        .arg(dir)
        // Bounded, so a run that reaches a display never waits on the startup error window.
        .args([
            "terminal",
            "invalid-underline-config",
            "--duration-secs",
            "30",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().unwrap(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            status => {
                let _ = child.kill();
                let output = child.wait_with_output();
                panic!(
                    "native startup did not reject {}: {status:?}, {output:?}",
                    config.display()
                );
            },
        }
    }
}

#[cfg(feature = "native-terminal")]
#[test]
fn underline_metrics_native_startup_reports_invalid_setting() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.kdl");
    fs::write(&config, "terminal { underline_thickness 65; }").unwrap();
    let output = native_startup_with_config(dir.path(), &config);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in [
        config.to_str().unwrap(),
        "underline_thickness",
        "between -64 and 64",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
}

#[cfg(feature = "native-terminal")]
#[test]
fn underline_metrics_native_startup_reports_nonregular_main() {
    use std::os::unix::ffi::OsStrExt;

    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("private");
    fs::create_dir(&private).unwrap();
    let config = private.join("config.kdl");
    let name = std::ffi::CString::new(config.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { nix::libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let output = native_startup_with_config(dir.path(), &config);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in [
        config.to_str().unwrap(),
        "not a regular file",
        "Restore a readable regular file",
    ] {
        assert!(stderr.contains(expected), "{stderr}");
    }
}

#[test]
fn underline_metrics_saved_reconfigure_keeps_the_session_responsive_after_fifo_refusal() {
    use std::{
        cell::RefCell,
        os::unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, OpenOptionsExt},
        },
        process::Output,
        time::{Duration, Instant},
    };
    use yinz_config::config::{Config, MANAGED_CONFIG_FILE_NAME};

    // Drop the reader after the fixture so a regressed server can finish opening the lock.
    let lock_reader = RefCell::new(None);
    let fixture = real_fixture::RealFixture::in_memory("underline-");
    let root = fixture.path();
    for directory in ["home", "tmp", "config.d"] {
        fs::create_dir(root.join(directory)).unwrap();
    }
    let main = root.join("config.kdl");
    fs::write(
        &main,
        "detachable_panes false\nload_plugins clear-defaults=true\n",
    )
    .unwrap();
    let layout = root.join("layout.kdl");
    fs::write(&layout, "layout { pane command=\"/bin/sh\"; }").unwrap();
    let managed = root.join("config.d").join(MANAGED_CONFIG_FILE_NAME);
    let lock = managed.with_file_name(".yinz-managed.kdl.lock");
    let run = |args: &[&str]| -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_yinz"));
        fixture.inherit(&mut command);
        for key in ["YINZ", "YINZ_SESSION_NAME", "YINZ_PANE_ID", "YINZ_PANE_REF"] {
            command.env_remove(key);
        }
        let mut child = command
            .env("HOME", root.join("home"))
            .env("TMPDIR", root.join("tmp"))
            .env("YINZ_SOCKET_DIR", fixture.socket_dir())
            .env("YINZ_TEST_CACHE_DIR", root.join("cache"))
            .env("SHELL", "/bin/sh")
            .current_dir(root)
            .arg("--config-dir")
            .arg(root)
            .arg("--config")
            .arg(&main)
            .arg("--data-dir")
            .arg(root.join("data"))
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => return child.wait_with_output().unwrap(),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                },
                status => {
                    eprintln!("CLI failed to complete {args:?}: {status:?}");
                    let _ = child.kill();
                    let _ = child.wait();
                    // Pair only after recording the failure, so the owned fixture
                    // guard can still shut the session down.
                    if managed.metadata().is_ok_and(|m| m.file_type().is_fifo()) {
                        let _ = fs::OpenOptions::new()
                            .write(true)
                            .custom_flags(nix::libc::O_NONBLOCK)
                            .open(&managed);
                    }
                    if lock.metadata().is_ok_and(|m| m.file_type().is_fifo()) {
                        *lock_reader.borrow_mut() = fs::OpenOptions::new()
                            .read(true)
                            .custom_flags(nix::libc::O_NONBLOCK)
                            .open(&lock)
                            .ok();
                    }
                    panic!("CLI failed to complete {args:?}: {status:?}");
                },
            }
        }
    };
    let started = run(&[
        "--layout",
        layout.to_str().unwrap(),
        "attach",
        "--create-background",
        "underline-test",
    ]);
    assert!(started.status.success(), "{started:?}");

    let reconfigure = |fragment: &str, write: bool| {
        let mut args = vec![
            "--session",
            "underline-test",
            "action",
            "reconfigure",
            "--kdl",
            fragment,
        ];
        if write {
            args.push("--write");
        }
        run(&args)
    };
    // A completed reconfigure establishes readiness on the same instruction loop.
    let ready = reconfigure("pane_frames true", false);
    assert!(ready.status.success(), "{ready:?}");
    let fragment = "terminal { underline_offset -2; }\nmouse_mode false";
    let original = "terminal { underline_thickness 3; }";
    for (fifo, detail, later_fragment) in [
        (&managed, "not a regular file", "pane_frames false"),
        (&lock, "regular lock file", "pane_frames true"),
    ] {
        if fifo == &lock {
            fs::remove_file(&lock).unwrap();
            fs::write(&managed, original).unwrap();
        }
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { nix::libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let refused = reconfigure(fragment, true);
        // The CLI maps a server action error with a message to exit status 2.
        assert_eq!(refused.status.code(), Some(2), "{refused:?}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        for expected in [fifo.to_str().unwrap(), detail, "then retry"] {
            assert!(stderr.contains(expected), "{stderr}");
        }
        assert!(fifo.symlink_metadata().unwrap().file_type().is_fifo());
        if fifo == &lock {
            assert_eq!(fs::read_to_string(&managed).unwrap(), original);
        }
        let later = reconfigure(later_fragment, false);
        assert!(later.status.success(), "{later:?}");
        assert!(fifo.symlink_metadata().unwrap().file_type().is_fifo());

        fs::remove_file(fifo).unwrap();
        if fifo == &managed {
            fs::write(&managed, original).unwrap();
        }
        let saved = reconfigure(fragment, true);
        assert!(saved.status.success(), "{saved:?}");
        let saved = Config::from_kdl(&fs::read_to_string(&managed).unwrap(), None).unwrap();
        assert_eq!(saved.terminal.underline_offset, Some(-2));
        assert_eq!(saved.terminal.underline_thickness, Some(3));
        assert_eq!(saved.options.mouse_mode, Some(false));
        assert!(lock.symlink_metadata().unwrap().is_file());
    }
}

#[test]
fn native_headless_uses_builtin_despite_extensionless_collision() {
    let fixture = NativeFixture::new();
    let layouts = fixture.config_dir.join("layouts");
    fs::create_dir(&layouts).unwrap();
    fs::write(
        layouts.join("default"),
        r#"layout { pane command="/bin/sh" { args "-c" "printf wrong-layout-marker; exec /bin/sh"; }; }"#,
    )
    .unwrap();
    let shell = fixture.fixture.path().join("native-shell");
    yinz_test_support::write_warm_script(&shell, "printf native-frame-marker\nexec /bin/sh");
    fs::write(
        &fixture.config,
        format!(
            "detachable_panes false\nload_plugins clear-defaults=true\ndefault_shell {:?}\n",
            shell.to_str().unwrap()
        ),
    )
    .unwrap();

    let path = fixture.fixture.path().join("builtin.frames");
    let recording = fixture.capture_until(
        "native-builtin",
        fixture
            .command()
            .args([
                "terminal",
                "native-builtin",
                "--create",
                "--headless",
                "--record",
            ])
            .arg(&path),
        &path,
        "the builtin layout's shell",
        |recording| recording.grid_and_marker(CONTENT).is_some(),
    );
    assert!(recording
        .frames
        .first()
        .is_some_and(FrameHeader::full_repaint));
    assert_eq!(recording.grid_and_marker(CONTENT), Some((120, 40)));
    assert!(recording.grid_and_marker("wrong-layout-marker").is_none());
}

/// Leave the client without usable stdio as well as without a controlling terminal: fd 0
/// closed and output in files under `logs`. Returns the stderr file.
fn without_tty(command: &mut Command, logs: &Path) -> PathBuf {
    fs::create_dir_all(logs).unwrap();
    let stderr = logs.join("stderr");
    command
        .stdout(fs::File::create(logs.join("stdout")).unwrap())
        .stderr(fs::File::create(&stderr).unwrap());
    // SAFETY: close is async-signal-safe and touches only the forked child's descriptor.
    unsafe {
        command.pre_exec(|| {
            if nix::libc::close(0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    stderr
}

impl NativeFixture {
    /// A headless capture of `session` without a terminal, detached once the pane appears.
    fn capture_without_tty(&self, session: &str, create: bool, label: &str) {
        let path = self.fixture.path().join(format!("{label}.frames"));
        let mut command = self.terminal(session, create, &path);
        without_tty(&mut command, &self.fixture.path().join(label));
        let mut child = attach(command.arg("--headless"), &path);
        let mut recording = Recording::default();
        while_running(
            child.child(),
            &format!("{label} repaint"),
            yinz_test_support::default_timeout(),
            || {
                recording.read(&path);
                recording.grid_and_marker(CONTENT)
            },
        );
        self.action(session, &["detach"]);
        assert_success(child.wait_with_output().unwrap());
    }

    /// A bounded headless startup without a terminal that must fail; returns its stderr.
    fn failure_without_tty(&self, args: &[&str], label: &str) -> String {
        let mut command = self.command();
        command
            .arg("terminal")
            .args(args)
            .args(["--headless", "--duration-secs", "30"]);
        let stderr = without_tty(&mut command, &self.fixture.path().join(label));
        let status = command.status().unwrap();
        let stderr = fs::read_to_string(stderr).unwrap();
        assert_eq!(status.code(), Some(1), "{label}: {stderr}");
        stderr
    }
}

#[test]
fn native_startup_without_tty_creates_and_reattaches() {
    let fixture = NativeFixture::new();
    fixture.capture_without_tty("no-tty", true, "created");
    fixture.capture_without_tty("no-tty", false, "reattached");
}

#[test]
fn native_startup_without_tty_reports_each_failure_class() {
    let fixture = NativeFixture::new();
    fixture.capture_without_tty("beta", true, "beta");
    fixture.capture_without_tty("alpha", true, "alpha");

    // With a server missed, this command would attach or create instead of refusing. The absent
    // directory, which a refusal never reaches, stops it before either.
    let absent = fixture.fixture.path().join("absent-cwd");
    let ambiguous = with_every_server_responding(wait_deadline(), || {
        let stderr = fixture.failure_without_tty(
            &["--working-directory", absent.to_str().unwrap()],
            "ambiguous",
        );
        if stderr.contains("resolve native working directory") {
            return Err(stderr);
        }
        Ok(stderr)
    });
    assert!(
        ambiguous.contains(
            "Several local sessions are running: alpha, beta. Choose one with \
             `yinz terminal <session>`."
        ),
        "{ambiguous}"
    );

    let missing = with_every_server_responding(wait_deadline(), || {
        let stderr = fixture.failure_without_tty(&["absent"], "missing");
        if ["alpha", "beta"].iter().any(|name| !stderr.contains(name)) {
            return Err(stderr);
        }
        Ok(stderr)
    });
    assert!(
        missing.contains(
            "Session \"absent\" does not exist. Create it with `yinz terminal --create absent`. \
             Running sessions: alpha, beta."
        ),
        "{missing}"
    );

    // A server that holds its socket without ever accepting.
    let contract = fixture
        .fixture
        .socket_dir()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    let socket = contract.join("wedged");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let inode = || {
        use std::os::unix::fs::MetadataExt;
        fs::symlink_metadata(&socket).unwrap().ino()
    };
    let bound = inode();
    for (args, label) in [
        (&["wedged"][..], "unresponsive"),
        (&["wedged", "--create"][..], "unresponsive-create"),
    ] {
        let unresponsive = fixture.failure_without_tty(args, label);
        assert!(
            unresponsive.contains("is not responding yet. Retry `yinz terminal -- wedged` in the same socket directory.") && unresponsive.contains(socket.to_str().unwrap()),
            "{unresponsive}"
        );
        assert!(!unresponsive.contains("does not exist"), "{unresponsive}");
        assert_eq!(inode(), bound, "{label} must not replace the wedged socket");
    }

    let not_a_directory = fixture.fixture.path().join("socket-file");
    fs::write(&not_a_directory, "").unwrap();
    let mut command = fixture.command();
    command.env("YINZ_SOCKET_DIR", &not_a_directory).args([
        "terminal",
        "--headless",
        "--duration-secs",
        "30",
    ]);
    let stderr = without_tty(&mut command, &fixture.fixture.path().join("discovery"));
    let status = command.status().unwrap();
    let discovery = fs::read_to_string(stderr).unwrap();
    assert_eq!(status.code(), Some(1), "{discovery}");
    assert!(
        discovery.contains("Failed to list existing Yinz sessions in the socket directory"),
        "{discovery}"
    );
    assert!(
        discovery.contains(&not_a_directory.display().to_string()),
        "{discovery}"
    );
    assert!(discovery.contains("YINZ_SOCKET_DIR="), "{discovery}");
}

#[test]
fn native_startup_preserves_launching_terminal_output_processing() {
    use nix::sys::termios::{tcgetattr, tcsetattr, OutputFlags, SetArg};

    let fixture = NativeFixture::new();
    let pty = nix::pty::openpty(None, None).unwrap();
    let processing = OutputFlags::OPOST | OutputFlags::ONLCR;
    let mut attrs = tcgetattr(&pty.slave).unwrap();
    attrs.output_flags.insert(processing);
    tcsetattr(&pty.slave, SetArg::TCSANOW, &attrs).unwrap();
    let path = fixture.fixture.path().join("pty.frames");
    // Creating a session forks its server from a client whose stdin is a shell's terminal.
    fixture.capture_until(
        "from-shell",
        fixture
            .headless_terminal("from-shell", true, &path)
            .stdin(Stdio::from(pty.slave.try_clone().unwrap())),
        &path,
        CONTENT,
        |recording| recording.grid_and_marker(CONTENT).is_some(),
    );
    let after = tcgetattr(&pty.slave).unwrap().output_flags;
    assert!(
        after.contains(processing),
        "the launching terminal lost output processing: {after:?}"
    );
}

/// Without a display, a graphical startup that would show its error in a window falls back to
/// stderr and the client log, keeping the root cause.
#[cfg(target_os = "linux")]
#[test]
fn native_graphical_startup_error_without_display_falls_back() {
    let fixture = NativeFixture::new();
    let run = |args: &[&str]| {
        // Piped stderr and no --duration-secs: this run would show the error window.
        let mut child = fixture
            .command()
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("XDG_RUNTIME_DIR")
            .arg("terminal")
            .args(args)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        loop {
            match child.try_wait().unwrap() {
                Some(_) => break child.wait_with_output().unwrap(),
                None if Instant::now() < deadline => {
                    std::thread::park_timeout(Duration::from_millis(20))
                },
                None => {
                    child.kill().unwrap();
                    panic!(
                        "graphical startup without a display did not exit: {:?}",
                        child.wait_with_output()
                    );
                },
            }
        }
    };

    let output = run(&["absent"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let display = "could not open a graphical display (DISPLAY/WAYLAND_DISPLAY)";
    assert!(stderr.contains(display), "{stderr}");
    assert!(stderr.contains("--headless"), "{stderr}");
    let log = fixture.log_text();
    assert!(
        log.contains(&format!("yinz terminal failed: {display}")),
        "{log}"
    );

    fs::write(&fixture.config, "terminal {\n initial_rows 1001\n}\n").unwrap();
    let output = run(&["bad-config", "--create"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    let diagnostic = format!("{}:2:", fixture.config.display());
    assert!(stderr.contains(&diagnostic), "{stderr}");
    assert!(!stderr.contains(display), "{stderr}");
    let log = fixture.log_text();
    assert!(
        log.lines()
            .any(|line| line.contains("yinz terminal failed:") && line.contains(&diagnostic)),
        "{log}"
    );
}

#[cfg(target_os = "linux")]
#[path = "native_terminal/clipboard_publisher.rs"]
mod clipboard_publisher;
#[cfg(target_os = "linux")]
#[path = "native_terminal/clipboard_replacement.rs"]
mod clipboard_replacement;
#[cfg(target_os = "linux")]
#[path = "native_terminal/desktop_fixture.rs"]
mod desktop_fixture;
#[path = "native_terminal/forwarded.rs"]
mod forwarded;
#[path = "native_terminal/index.rs"]
mod index;
#[path = "native_terminal/negotiation.rs"]
mod negotiation;
#[path = "native_terminal/remote.rs"]
mod remote;
#[path = "native_terminal/resurrection.rs"]
mod resurrection;
#[path = "native_terminal/scene.rs"]
mod scene;

#[test]
fn native_refusal_prefix_headless() {
    negotiation::refusal();
}

#[path = "native_terminal/render_compression.rs"]
mod render_compression;
