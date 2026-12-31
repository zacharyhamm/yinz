//! `yinz terminal --remote` over real SSH: this worktree's binary reaches the fixture through
//! its `yinz-remote-pane` ssh_config alias, as a desktop launch would. Run with:
//! cargo x remote-test --build
//! cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::<name>
//!
//! The Docker fixture is one far machine for every checkout on this host. These tests remove
//! only the uniquely named sessions they create, and assume no concurrent remote-test run from
//! another worktree. Graphical cases also need this host's display. The tests on a slow link,
//! `quic_window_*` and `predicted_text_over_*`, take the fixture themselves and also run through
//! nextest.
//!
//! The `sequential_ssh` module name routes the tests to the root binary's remote suite.

#[cfg(target_os = "linux")]
#[path = "native_terminal/desktop_fixture.rs"]
#[expect(dead_code, reason = "the SSH window only needs the Wayland desktop")]
mod desktop_fixture;

#[path = "continuous_typing_metrics.rs"]
mod continuous_typing_metrics;

#[path = "."]
pub(crate) mod sequential_ssh {
    #[path = "navigation.rs"]
    mod quic_navigation;
    use super::continuous_typing_metrics::Trace;
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};
    use yinz_native_terminal::emulation::terminal::TerminalState;
    use yinz_native_terminal::ForwardedWindow;
    use yinz_test_support::{
        remote_fixture::{Identity, Lease},
        remote_link::{relay_forwarders, LinkProfile, Profile, UdpSwitch},
    };

    const HOST: &str = "yinz-remote-pane";
    const GUEST_CONFIG: &str = "~/.config/yinz/config.kdl";
    const TIMEOUT: Duration = Duration::from_secs(120);

    #[test]
    fn routes_to_the_sequential_remote_suite() {
        let module = module_path!();
        let (_, path) = module.split_once("::").unwrap();
        assert_eq!(path, "tests::native_terminal_remote_ssh::sequential_ssh");
    }

    fn repo() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn shim() -> PathBuf {
        repo().join("target/remote-test/bin/ssh")
    }

    fn binary() -> PathBuf {
        repo().join("target/debug/yinz")
    }

    /// Takes the fixture, for tests that also run through nextest. It has to be built from this
    /// commit, unless `cargo x remote-test --test` holds the lease.
    fn fixture() -> Option<Lease> {
        assert!(
            shim().exists(),
            "no ssh shim; run 'cargo x remote-test --build' first"
        );
        let lease = Lease::acquire_unless_inherited().expect("another run is using the fixture");
        // An earlier test may have been killed while it held the proxy off.
        proxy_set_enabled(true);
        if let Some(lease) = &lease {
            Identity::read(&repo(), lease)
                .expect("run 'cargo x remote-test --build' at this commit first");
        }
        lease
    }

    /// The built binary, because this test process is not `yinz`.
    fn tunnel_helper() -> std::io::Result<PathBuf> {
        Ok(binary())
    }

    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', "'\\''"))
    }

    fn far_output(script: &str, stdin: Option<&str>) -> std::process::Output {
        use std::io::Write;
        let mut child = Command::new(shim())
            .args([HOST, script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        if let Some(stdin) = stdin {
            input.write_all(stdin.as_bytes()).unwrap();
        }
        drop(input);
        child.wait_with_output().unwrap()
    }

    fn far(script: &str, stdin: Option<&str>) {
        let output = far_output(script, stdin);
        assert!(output.status.success(), "{script}: {output:?}");
    }

    fn unique(prefix: &str) -> String {
        format!(
            "{prefix}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..10]
        )
    }

    /// Far sessions and files this test made, removed on success and on panic alike.
    struct Far {
        sessions: std::sync::Mutex<Vec<String>>,
        root: String,
    }

    impl Far {
        fn new() -> Self {
            let root = format!("/tmp/{}", unique("yntr"));
            // Direct `terminal --remote --create` sessions load the guest's default config.
            // Provide one on a fresh guest so the first-run wizard cannot take input focus.
            far(
                &format!(
                    "mkdir -p {root} ~/.config/yinz && cat > {root}/config.kdl && \
                     if [ ! -e {GUEST_CONFIG} ] && [ ! -L {GUEST_CONFIG} ]; then \
                     ln -s {root}/config.kdl {GUEST_CONFIG}; fi"
                ),
                Some("show_startup_tips false\n"),
            );
            Self {
                sessions: Default::default(),
                root,
            }
        }

        fn own(&self, name: &str) {
            self.sessions.lock().unwrap().push(name.to_owned());
        }

        fn upload(&self, file: &str, contents: &str) -> String {
            let path = format!("{}/{file}", self.root);
            far(&format!("cat > {path}"), Some(contents));
            path
        }

        /// Start `name` in the background with one borderless pane running `command`.
        fn create(&self, name: &str, command: &str, args: &[&str]) {
            self.own(name);
            let args: Vec<String> = args.iter().map(|arg| format!("\"{arg}\"")).collect();
            let layout = format!(
                "layout {{ pane borderless=true command=\"{command}\" {{ args {}; }}; }}",
                args.join(" ")
            );
            let config = format!("{}/config.kdl", self.root);
            far(
                &format!(
                    "yinz --config {} --layout-string {} attach --create-background {name}",
                    quote(&config),
                    quote(&layout)
                ),
                None,
            );
        }

        fn type_into(&self, name: &str, text: &str) {
            far(
                &format!("yinz --session {name} action write-chars {}", quote(text)),
                None,
            );
        }
    }

    impl Drop for Far {
        fn drop(&mut self) {
            let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let root = &self.root;
            let mut script = format!(
                "if [ {GUEST_CONFIG} -ef {root}/config.kdl ]; then rm {GUEST_CONFIG}; fi; rm -rf {root}"
            );
            for name in sessions.iter() {
                script.push_str(&format!("; yinz kill-session {name} >/dev/null 2>&1"));
            }
            let _ = far_output(&format!("{script}; true"), None);
        }
    }

    /// How the wrapper `ssh` changes OpenSSH for one run.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mode {
        Pass,
        /// Hold the forward without starting it, until killed.
        Hang,
        /// Disable every authentication method, as a missing key does under BatchMode.
        Auth,
        /// Check the host key against an empty known_hosts.
        HostKey,
        /// Ask the far binary for a relay command that it does not have, as every release before
        /// the relay would answer.
        Older,
    }

    impl Mode {
        fn as_str(self) -> &'static str {
            match self {
                Mode::Pass => "pass",
                Mode::Hang => "hang",
                Mode::Auth => "auth",
                Mode::HostKey => "hostkey",
                Mode::Older => "older",
            }
        }
    }

    /// An isolated local client: its own home, runtime and socket directories, and a wrapper
    /// `ssh` in front of the fixture's shim that records every forward's pid.
    struct Local {
        dir: tempfile::TempDir,
    }

    impl Local {
        fn new() -> Self {
            assert!(
                shim().exists(),
                "no ssh shim; run 'cargo x remote-test --build' first"
            );
            let local = Self::without_ssh();
            let root = local.root();
            // Command-line options precede the shim's -F, and OpenSSH keeps the first value.
            yinz_test_support::write_warm_script(
                &root.join("bin/ssh"),
                &format!(
                    r#"case "$YINZ_TEST_SSH_MODE" in
  auth) set -- -o PubkeyAuthentication=no -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no "$@" ;;
  hostkey) set -- -o UserKnownHostsFile=/dev/null -o StrictHostKeyChecking=yes "$@" ;;
esac
case " $* " in
  *" -L "*)
    echo $$ >> '{forwards}'
    [ "$YINZ_TEST_SSH_MODE" = hang ] && exec sleep 1000 ;;
  *"'remote-relay'"*)
    if [ "$YINZ_TEST_SSH_MODE" = older ]; then
      for arg; do
        shift
        case "$arg" in
          *"'remote-relay'"*) arg=$(printf %s "$arg" | sed "s/'remote-relay'/'remote-relay-x'/") ;;
        esac
        set -- "$@" "$arg"
      done
      {shim} "$@" 2> '{older}'
      status=$?
      sed 's/remote-relay-x/remote-relay/g' '{older}' >&2
      exit $status
    fi
    if [ -f '{switch}' ]; then
      {{ {shim} "$@"; echo $? > '{status}'; }} | {{
        if IFS= read -r line; then
          printf '%s\n' "$line" | sed 's/.*"port":\([0-9]*\).*/\1/' > '{relay}.part'
          mv '{relay}.part' '{relay}'
          printf '%s\n' "$line" | sed "s/\"port\":[0-9]*/\"port\":$(cat '{switch}')/"
        fi
        cat
      }}
      exit "$(cat '{status}')"
    fi ;;
esac
exec {shim} "$@""#,
                    forwards = root.join("forwards").display(),
                    older = root.join("older-reply").display(),
                    switch = root.join("switch-port").display(),
                    relay = root.join("relay-port").display(),
                    status = root.join("relay-status").display(),
                    shim = quote(shim().to_str().unwrap()),
                ),
            );
            local
        }

        fn without_ssh() -> Self {
            assert!(binary().exists(), "no {}", binary().display());
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            for sub in ["bin", "home", "tmp", "sockets", "config"] {
                std::fs::create_dir(root.join(sub)).unwrap();
            }
            std::fs::write(root.join("config/config.kdl"), "").unwrap();
            Self { dir }
        }

        fn root(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        /// Configure `transport` for the spawned binary and for in-process windows, whose
        /// options this returns. The configured environment leads the latter to the wrapper.
        fn configure(&self, transport: &str) -> yinz_cli::args::CliArgs {
            self.configure_terminal(&format!("remote_transport {transport:?}"))
        }

        /// As [`Self::configure`], with `settings` as the contents of the `terminal` block.
        fn configure_terminal(&self, settings: &str) -> yinz_cli::args::CliArgs {
            let config = self.root().join("config/config.kdl");
            std::fs::write(
                &config,
                format!(
                    "env {{\n    PATH {:?}\n}}\nterminal {{\n    {settings}\n}}\n",
                    self.path_env()
                ),
            )
            .unwrap();
            yinz_cli::args::CliArgs {
                config: Some(config),
                config_dir: Some(self.root().join("config")),
                ..Default::default()
            }
        }

        /// Lead this client's next tunnel through a switch that can change its address. The
        /// wrapper reports the switch's port in place of the relay's.
        fn switch(&self) -> UdpSwitch {
            let relay = self.root().join("relay-port");
            let switch = UdpSwitch::start(move || {
                // Written before the answer that starts the helper.
                let port = std::fs::read_to_string(relay).unwrap();
                relay_forwarders(port.trim().parse().unwrap())
            })
            .unwrap();
            let port = switch.address().port().to_string();
            std::fs::write(self.root().join("switch-port"), port).unwrap();
            switch
        }

        /// The spawned binary's `YINZ_SOCKET_DIR`.
        fn sockets(&self) -> PathBuf {
            self.root().join("sockets")
        }

        fn paths(&self) -> yinz_runtime::RuntimePaths {
            let mut inputs = yinz_runtime::PathInputs::for_root(&self.root());
            inputs.socket_dir = Some(self.sockets());
            yinz_runtime::RuntimePaths::resolve(&inputs).unwrap()
        }

        /// Where the spawned binary opens its forwards' sockets: `client_socket` puts them
        /// beside its contract socket directory, `<YINZ_SOCKET_DIR>/cv1`.
        fn tunnels(&self) -> PathBuf {
            self.sockets().join("client")
        }

        fn path_env(&self) -> String {
            format!(
                "{}:{}:{}",
                self.root().join("bin").display(),
                shim().parent().unwrap().display(),
                std::env::var("PATH").unwrap()
            )
        }

        /// The local binary, isolated from the caller's sessions and configuration, without a
        /// controlling terminal and with its output in files under `label`.
        fn command(&self, mode: Mode, args: &[&str], label: &str) -> (Command, PathBuf) {
            let root = self.root();
            let logs = root.join(label);
            std::fs::create_dir_all(&logs).unwrap();
            let stderr = logs.join("stderr");
            let mut command = Command::new(binary());
            for key in ["YINZ", "YINZ_SESSION_NAME", "YINZ_PANE_ID", "YINZ_PANE_REF"] {
                command.env_remove(key);
            }
            command
                .env("PATH", self.path_env())
                .env("YINZ_TEST_SSH_MODE", mode.as_str())
                .env("HOME", root.join("home"))
                .env("TMPDIR", root.join("tmp"))
                .env("XDG_CONFIG_HOME", root.join("home/.config"))
                .env("XDG_DATA_HOME", root.join("home/.local/share"))
                .env("XDG_CACHE_HOME", root.join("home/.cache"))
                .env("YINZ_SOCKET_DIR", self.sockets())
                .arg("--config")
                .arg(root.join("config/config.kdl"))
                .arg("--config-dir")
                .arg(root.join("config"))
                .args(args)
                .stdin(Stdio::null())
                .stdout(std::fs::File::create(logs.join("stdout")).unwrap())
                .stderr(std::fs::File::create(&stderr).unwrap());
            // SAFETY: setsid is async-signal-safe and touches only the forked child.
            unsafe {
                command.pre_exec(|| {
                    nix::unistd::setsid()
                        .map(drop)
                        .map_err(std::io::Error::from)
                });
            }
            (command, stderr)
        }

        /// `yinz terminal --remote HOST ARGS`.
        fn terminal(&self, mode: Mode, args: &[&str], label: &str) -> (Command, PathBuf) {
            let mut all = vec!["terminal", "--remote", HOST];
            all.extend_from_slice(args);
            self.command(mode, &all, label)
        }

        /// A local command through the wrapper that must succeed; returns its stdout.
        fn run(&self, args: &[&str], label: &str) -> String {
            let (mut command, stderr) = self.command(Mode::Pass, args, label);
            let status = command.status().unwrap();
            let stdout = std::fs::read_to_string(self.root().join(label).join("stdout")).unwrap();
            assert!(
                status.success(),
                "{args:?}: {status}: {stdout} {}",
                std::fs::read_to_string(stderr).unwrap()
            );
            stdout
        }

        fn forwards(&self) -> Vec<i32> {
            std::fs::read_to_string(self.root().join("forwards"))
                .unwrap_or_default()
                .lines()
                .map(|pid| pid.parse().unwrap())
                .collect()
        }

        /// The spawned binary's logged reason for SSH forwarding instead of the QUIC tunnel.
        fn fallback(&self) -> Option<String> {
            let uid = nix::unistd::getuid();
            let log = self
                .root()
                .join(format!("tmp/yinz-{uid}/yinz-log/yinz.log"));
            let log = std::fs::read_to_string(log).unwrap();
            log.lines()
                .find(|line| line.contains("instead of the QUIC tunnel"))
                .map(str::to_owned)
        }

        /// Sockets left in the tunnel directory. A run that started a forward made the
        /// directory, so it may be missing only while no forward has started.
        fn client_sockets(&self) -> Vec<PathBuf> {
            match std::fs::read_dir(self.tunnels()) {
                Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let forwards = self.forwards();
                    assert!(
                        forwards.is_empty(),
                        "forwards {forwards:?} started without the tunnel directory {}",
                        self.tunnels().display()
                    );
                    vec![]
                },
                Err(error) => panic!("read {}: {error}", self.tunnels().display()),
            }
        }

        /// While attached, the one live forward's socket is in the tunnel directory, so
        /// `released` checks the directory the binary uses.
        fn forwarding(&self) {
            let sockets = self.client_sockets();
            assert_eq!(
                sockets.len(),
                1,
                "tunnel sockets while attached: {sockets:?}"
            );
        }

        /// Every forward any run started is gone, with no socket left behind.
        fn released(&self) {
            for pid in self.forwards() {
                wait_until(&format!("forward {pid} to be gone"), || gone(pid));
            }
            assert_eq!(self.client_sockets(), Vec::<PathBuf>::new());
        }

        fn listed(&self, name: &str) -> bool {
            self.run(&["list-sessions", "--remote", HOST], "list-sessions")
                .contains(name)
        }

        /// Run `ssh HOST true` through the wrapper in `mode`; it must fail with `expected`.
        fn validate_failing_wrapper(&self, mode: Mode, expected: &str) {
            let output = Command::new(self.root().join("bin/ssh"))
                .env("PATH", self.path_env())
                .env("YINZ_TEST_SSH_MODE", mode.as_str())
                .args([HOST, "true"])
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(255), "wrapper fixture: {stderr}");
            assert!(stderr.contains(expected), "wrapper fixture: {stderr}");
        }
    }

    fn gone(pid: i32) -> bool {
        kill(Pid::from_raw(pid), None) == Err(nix::errno::Errno::ESRCH)
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }

    fn wait_exit(child: &mut Child, what: &str) -> ExitStatus {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("timed out waiting for {what}");
            }
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }

    fn assert_graphical() {
        #[cfg(target_os = "linux")]
        assert!(
            std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some(),
            "graphical cases need DISPLAY or WAYLAND_DISPLAY"
        );
    }

    /// Frames of a growing `--record` capture, replayed.
    struct Replay {
        state: Option<TerminalState>,
        applied: usize,
    }

    impl Replay {
        fn new() -> Self {
            Self {
                state: None,
                applied: 0,
            }
        }

        fn read(&mut self, path: &Path) {
            let Ok(bytes) = std::fs::read(path) else {
                return;
            };
            let mut rest = &bytes[self.applied..];
            while let Some(length) = rest.get(..4) {
                let length = u32::from_le_bytes(length.try_into().unwrap()) as usize;
                let Some(frame) = rest.get(4..4 + length) else {
                    break;
                };
                let header = *yinz_types::structured_render::decode(frame)
                    .unwrap()
                    .header();
                self.state
                    .get_or_insert_with(|| {
                        TerminalState::new(header.rows.into(), header.cols.into())
                    })
                    .apply_frame(frame)
                    .unwrap();
                rest = &rest[4 + length..];
            }
            self.applied = bytes.len() - rest.len();
        }

        fn painted(&self) -> bool {
            self.state.is_some()
        }

        /// The recorded grid as (rows, cols).
        fn grid(&self) -> (usize, usize) {
            self.state
                .as_ref()
                .map_or((0, 0), |state| (state.size().rows, state.size().cols))
        }

        fn lines(&self) -> Vec<String> {
            let Some(state) = &self.state else {
                return vec![];
            };
            let size = state.size();
            (0..size.rows)
                .map(|r| {
                    (0..size.cols)
                        .map(|c| state.screen().cell(r, c).character())
                        .collect::<String>()
                })
                .collect()
        }

        fn shows(&self, marker: &str) -> bool {
            self.lines().iter().any(|line| line.contains(marker))
        }
    }

    /// Wait while `child` runs until its recording at `path` satisfies `done`.
    fn watch(
        child: &mut Child,
        path: &Path,
        replay: &mut Replay,
        what: &str,
        done: impl Fn(&Replay) -> bool,
    ) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            replay.read(path);
            if done(replay) {
                return;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("yinz terminal exited with {status} before {what}");
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                let images = replay.state.as_ref().map(|state| {
                    (
                        state.graphics().placements().count(),
                        state.sixels().chunks().count(),
                    )
                });
                panic!(
                    "timed out waiting for {what}; images (kitty, sixel) {images:?}; screen:\n{}",
                    replay.lines().join("\n")
                );
            }
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }

    /// A text marker. Images need the cell size a window reports, so the spawned window in
    /// `graphical_resize_and_exit` checks them; a headless capture has none.
    const TEXT: &str = "printf 'TEXT-%s\\n' READY\n";

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn create_attach_render_detach_exit_without_leaks() {
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-create");
        far.own(&name);
        let text = far.upload("text.sh", TEXT);
        let capture = local.root().join("create.frames");
        let (mut command, stderr) = local.terminal(
            Mode::Pass,
            &[
                &name,
                "--create",
                "--headless",
                "--record",
                capture.to_str().unwrap(),
            ],
            "create",
        );
        let mut child = command.spawn().unwrap();
        let mut replay = Replay::new();
        watch(
            &mut child,
            &capture,
            &mut replay,
            "the first repaint",
            |r| r.painted(),
        );
        local.forwarding();
        far.type_into(&name, &format!("sh {text}\n"));
        watch(
            &mut child,
            &capture,
            &mut replay,
            "the far-side text",
            |r| r.shows("TEXT-READY"),
        );
        local.run(
            &["--session", &name, "--remote", HOST, "action", "detach"],
            "detach-1",
        );
        let status = wait_exit(&mut child, "the detached client to exit");
        assert!(
            status.success(),
            "{status}: {}",
            std::fs::read_to_string(stderr).unwrap()
        );
        local.released();

        // Reattach by name, then by discovery of the only running session.
        for (label, args) in [
            ("reattach", vec![name.as_str(), "--headless"]),
            ("discover", vec!["--headless"]),
        ] {
            let capture = local.root().join(format!("{label}.frames"));
            let mut args = args;
            args.extend(["--record", capture.to_str().unwrap()]);
            let (mut command, stderr) = local.terminal(Mode::Pass, &args, label);
            let mut child = command.spawn().unwrap();
            let mut replay = Replay::new();
            watch(
                &mut child,
                &capture,
                &mut replay,
                "the session's text",
                |r| r.shows("TEXT-READY"),
            );
            if label == "reattach" {
                local.run(
                    &["--session", &name, "--remote", HOST, "action", "detach"],
                    "detach-2",
                );
            } else {
                // Ending the session from the far side ends the attachment.
                let output = far_output(&format!("yinz kill-session {name}"), None);
                assert!(output.status.success(), "{output:?}");
            }
            let status = wait_exit(&mut child, &format!("{label} to exit"));
            assert!(
                status.success(),
                "{label}: {status}: {}",
                std::fs::read_to_string(stderr).unwrap()
            );
            local.released();
        }
    }

    /// The remote pane reports its size on every resize. Over the forward, its report matches
    /// the grid the window recorded. Once the gate file named by its argument exists and the
    /// window has reported its cell size, it draws a Kitty and a Sixel image.
    const SIZES: &str = r#"import fcntl, os, signal, struct, sys, termios, time
def winsize():
    return struct.unpack("HHHH", fcntl.ioctl(1, termios.TIOCGWINSZ, bytes(8)))
def size(*_):
    rows, cols, _, _ = winsize()
    os.write(1, f"SIZE-{rows}x{cols}\n".encode())
signal.signal(signal.SIGWINCH, size)
size()
while not os.path.exists(sys.argv[1]) or 0 in winsize()[2:]:
    time.sleep(0.05)
os.write(1, b"\033_Ga=T,f=32,s=1,v=1,i=7;/////w==\033\\\n")
os.write(1, b'\033P0;1;0q"1;1;8;6#0;2;100;0;0!8~\033\\\n')
os.write(1, b"IMAGES-DONE\n")
while True:
    time.sleep(1)
"#;

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires the Docker SSH fixture, sway, grim and ImageMagick"]
    fn local_config_reload() {
        use super::desktop_fixture::{bounded_output, Desktop};
        let _lease = fixture();
        let desktop = Desktop::sway("config");
        let guest = Far::new();
        let local = Local::new();
        let name = unique("ynt-config");
        guest.create(&name, "sh", &["-c", "echo READY; exec sleep 600"]);
        let picture = |color: &str| {
            let path = local.root().join(format!("{color}.png"));
            assert!(Command::new("convert")
                .args(["-size", "8x8", &format!("xc:{color}")])
                .arg(&path)
                .status()
                .unwrap()
                .success());
            format!("background_image {path:?}")
        };
        let red = picture("red");
        let blue = picture("blue");
        let main = |image: &str| {
            local.configure_terminal(&format!(
                "remote_transport \"ssh\"\n    opacity 0.1\n    {image}"
            ));
        };
        main(&red);
        let capture = local.root().join("config.frames");
        let (mut command, stderr) = local.terminal(
            Mode::Pass,
            &[
                &name,
                "--record",
                capture.to_str().unwrap(),
                "--startup-mode",
                "fullscreen",
            ],
            "reload",
        );
        let mut child = command
            .env_remove("DISPLAY")
            .env("XDG_RUNTIME_DIR", &desktop.runtime)
            .env("WAYLAND_DISPLAY", &desktop.socket_name)
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .spawn()
            .unwrap();
        watch(
            &mut child,
            &capture,
            &mut Replay::new(),
            "remote shell",
            |r| r.shows("READY"),
        );
        let mut visible = |color: &str, channel: usize| {
            wait_until(color, || {
                assert!(
                    child.try_wait().unwrap().is_none(),
                    "{}",
                    std::fs::read_to_string(&stderr).unwrap()
                );
                let shot = bounded_output(
                    desktop.wayland_client("grim").args(["-t", "ppm", "-"]),
                    Duration::from_secs(5),
                );
                assert!(
                    shot.status.success(),
                    "{}",
                    String::from_utf8_lossy(&shot.stderr)
                );
                let rgb = shot.stdout.splitn(4, |b| *b == b'\n').nth(3).unwrap();
                // A majority of the private screen must show the requested solid image.
                rgb.chunks_exact(3)
                    .filter(|p| p[channel] > 180 && p[(channel + 1) % 3] < 90)
                    .count()
                    > rgb.len() / 6
            });
        };
        visible("initial red", 0);
        main(&blue);
        visible("blue main", 2);
        let dir = local.root().join("config/config.d");
        std::fs::create_dir_all(&dir).unwrap();
        let layer = dir.join("wallpaper.kdl");
        let write = |path: &Path, image: &str| {
            std::fs::write(path, format!("terminal {{ {image}; }}")).unwrap()
        };
        write(&layer, &red);
        visible("red drop-in", 0);
        let next = dir.join("next");
        write(&next, &picture("lime"));
        std::fs::rename(next, &layer).unwrap();
        visible("green replacement", 1);
        std::fs::remove_file(layer).unwrap();
        visible("blue main after deletion", 2);
        far(
            &format!(
                "printf 'show_startup_tips false\\n' | cmp - {}/config.kdl",
                guest.root
            ),
            None,
        );
        local.run(
            &["--session", &name, "--remote", HOST, "action", "detach"],
            "detach",
        );
        assert!(wait_exit(&mut child, "window detach").success());
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture and a graphical desktop"]
    fn graphical_resize_and_exit() {
        assert_graphical();
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-resize");
        let sizes = far.upload("sizes.py", SIZES);
        let gate = format!("{}/draw", far.root);
        far.create(&name, "python3", &[&sizes, &gate]);
        let capture = local.root().join("resize.frames");
        let (mut command, stderr) = local.terminal(
            Mode::Pass,
            &[
                &name,
                "--record",
                capture.to_str().unwrap(),
                "--rows",
                "9",
                "--cols",
                "37",
                "--startup-mode",
                "maximized",
            ],
            "resize",
        );
        let mut child = command.spawn().unwrap();
        let mut replay = Replay::new();
        watch(
            &mut child,
            &capture,
            &mut replay,
            "the pane to report the window's grid",
            |r| {
                let (rows, cols) = r.grid();
                // The pane must report the maximized grid after the initial seed.
                (rows, cols) != (9, 37) && r.painted() && r.shows(&format!("SIZE-{rows}x{cols}"))
            },
        );
        // Images through the public command: the window reports its cell size over the
        // forward, the session composes both images, and the recording receives them.
        assert_eq!(far.upload("draw", ""), gate);
        watch(
            &mut child,
            &capture,
            &mut replay,
            "a Kitty and a Sixel image",
            |r| {
                r.shows("IMAGES-DONE")
                    && r.state.as_ref().is_some_and(|state| {
                        state.graphics().placements().next().is_some()
                            && state.sixels().chunks().next().is_some()
                    })
            },
        );
        local.run(
            &["--session", &name, "--remote", HOST, "action", "detach"],
            "detach",
        );
        let status = wait_exit(&mut child, "the window to close on detach");
        assert!(
            status.success(),
            "{status}: {}",
            std::fs::read_to_string(stderr).unwrap()
        );
        local.released();
    }

    /// Echo each input read in raw mode as hex, enable SGR mouse reports, report resizes, and
    /// on `g` draw a Kitty and a Sixel image, once the window has reported its cell size.
    const INPUT: &str = r#"import os, signal, struct, fcntl, termios, tty
def size(*_):
    rows, cols, width, height = struct.unpack("HHHH", fcntl.ioctl(1, termios.TIOCGWINSZ, bytes(8)))
    os.write(1, f"SIZE-{rows}x{cols}-{width}x{height}\r\n".encode())
signal.signal(signal.SIGWINCH, size)
tty.setraw(0)
os.write(1, b"\033[?1000h\033[?1006hINPUT-READY\r\n")
received = 0
while True:
    try:
        data = os.read(0, 1024)
    except InterruptedError:
        continue
    os.write(1, f"GOT-{data.hex()}\r\n".encode())
    received += len(data)
    if data == b"b":
        os.write(1, f"BYTES-{received}\r\n".encode())
    if data in (b"c", b"p"):
        os.write(1, b"\033[16t" if data == b"c" else b"\033[14t")
        reply = bytearray()
        while not reply.endswith(b"t"):
            reply.extend(os.read(0, 1))
        os.write(1, f"GEOMETRY-{reply.hex()}\r\n".encode())
    if data == b"g":
        os.write(1, b"\033_Ga=T,f=32,s=1,v=1,i=7;/////w==\033\\\r\n")
        os.write(1, b'\033P0;1;0q"1;1;8;6#0;2;100;0;0!8~\033\\\r\n')
        os.write(1, b"IMAGES-DONE\r\n")
"#;

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn input_over_the_prepared_forward() {
        use yinz_native_terminal::ForwardedWindow;
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-input");
        let script = far.upload("input.py", INPUT);
        far.create(&name, "python3", &[&script]);
        // The production preparation, reaching ssh through the configured environment.
        let config = local.root().join("config/config.kdl");
        std::fs::write(
            &config,
            format!("env {{\n    PATH {:?}\n}}\n", local.path_env()),
        )
        .unwrap();
        let opts = yinz_cli::args::CliArgs {
            config: Some(config),
            config_dir: Some(local.root().join("config")),
            ..Default::default()
        };
        let paths = local.paths();
        let prepare_opts = opts.clone();
        let session = name.clone();
        let mut window = ForwardedWindow::start_remote(
            opts,
            yinz_cli::args::TerminalArgs {
                rows: Some(16),
                cols: Some(60),
                ..Default::default()
            },
            HOST.into(),
            Box::new(move |cancelled: &AtomicBool, limit| {
                crate::native_remote::prepare(
                    &paths,
                    &prepare_opts,
                    HOST,
                    Some(&session),
                    false,
                    tunnel_helper,
                    cancelled,
                    limit,
                )
                .map(|(prepared, _)| prepared)
            }),
            None,
            TIMEOUT,
        )
        .unwrap();
        window
            .pump_until("the pane to be ready", TIMEOUT, |w| w.shows("INPUT-READY"))
            .unwrap();
        window.key("a").unwrap();
        window
            .pump_until("the key", TIMEOUT, |w| w.shows("GOT-61"))
            .unwrap();
        window.key("g").unwrap();
        window
            .pump_until("a Kitty and a Sixel image", TIMEOUT, |w| {
                w.shows("IMAGES-DONE")
                    && w.state().graphics().placements().next().is_some()
                    && w.state().sixels().chunks().next().is_some()
            })
            .unwrap();
        window.paste("xyz").unwrap();
        window
            .pump_until("the paste", TIMEOUT, |w| w.shows("78797a"))
            .unwrap();
        window.pointer(3, 5).unwrap();
        window.left_button(true).unwrap();
        window.left_button(false).unwrap();
        // An SGR mouse report starts with ESC [ <.
        window
            .pump_until("the mouse report", TIMEOUT, |w| w.shows("GOT-1b5b3c"))
            .unwrap();
        window
            .resize(yinz_types::pane_size::Size { rows: 20, cols: 70 })
            .unwrap();
        window
            .pump_until("the resize", TIMEOUT, |w| w.shows("SIZE-20x70"))
            .unwrap();
        let forwards = local.forwards();
        assert_eq!(forwards.len(), 1, "{forwards:?}");
        drop(window);
        // The forward is this test process's child, owned by the window's attachment.
        let pid = Pid::from_raw(forwards[0]);
        assert_eq!(
            nix::sys::wait::waitpid(pid, Some(nix::sys::wait::WaitPidFlag::WNOHANG)),
            Err(nix::errno::Errno::ECHILD),
            "the forward outlived the window"
        );
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn auth_and_host_key_failures_through_the_cli() {
        let local = Local::new();
        for (mode, expected) in [
            (Mode::Auth, vec!["Permission denied", "Check key/agent authentication"]),
            (
                Mode::HostKey,
                vec![
                    "Host key verification failed.",
                    "Verify yinz-remote-pane's host key by connecting once with `ssh yinz-remote-pane` in a terminal, then retry.",
                ],
            ),
        ] {
            local.validate_failing_wrapper(mode, expected[0]);
            // A SESSION fails in the bootstrap; without one, discovery fails first.
            for (session, step) in [(Some("any-session"), "bootstrap"), (None, "discovery")] {
                let mut args: Vec<&str> = session.into_iter().collect();
                args.extend(["--headless", "--duration-secs", "60"]);
                let label = format!("{}-{step}", mode.as_str());
                let (mut command, stderr) = local.terminal(mode, &args, &label);
                let status = command.status().unwrap();
                let stderr = std::fs::read_to_string(stderr).unwrap();
                assert_eq!(status.code(), Some(1), "{label}: {stderr}");
                assert!(
                    stderr.contains(&format!("SSH {step} on {HOST} failed")),
                    "{label}: {stderr}"
                );
                for expected in &expected {
                    assert!(stderr.contains(expected), "{label}: {stderr}");
                }
                assert!(local.forwards().is_empty(), "a failed {step} started a forward");
                local.released();
            }
        }
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn sigterm_during_real_bootstrap() {
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-cancel");
        far.create(&name, "sh", &["-c", "echo READY; exec sleep 100000"]);
        let (mut command, stderr) = local.terminal(Mode::Hang, &[&name, "--headless"], "cancel");
        let mut child = command.spawn().unwrap();
        wait_until("the forward to start", || !local.forwards().is_empty());
        kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).unwrap();
        let status = wait_exit(&mut child, "the cancelled run to exit");
        let stderr = std::fs::read_to_string(stderr).unwrap();
        assert_eq!(status.code(), Some(143), "{stderr}");
        assert!(!stderr.contains("Error:"), "{stderr}");
        local.released();
    }

    /// Attach, wait for the far-side marker, signal, and check the forward is released while
    /// the session keeps running.
    fn post_attach_signal(
        far: &Far,
        local: &Local,
        name: &str,
        extra: &[&str],
        sig: Signal,
        label: &str,
    ) {
        let capture = local.root().join(format!("{label}.frames"));
        let mut args = vec![name, "--record", capture.to_str().unwrap()];
        args.extend_from_slice(extra);
        let (mut command, stderr) = local.terminal(Mode::Pass, &args, label);
        let mut child = command.spawn().unwrap();
        let mut replay = Replay::new();
        watch(
            &mut child,
            &capture,
            &mut replay,
            "the first repaint",
            |r| r.painted(),
        );
        let marker = format!("MARK-{label}");
        far.type_into(name, &format!("echo {}{}\n", &marker[..5], &marker[5..]));
        watch(
            &mut child,
            &capture,
            &mut replay,
            "the far-side marker",
            |r| r.shows(&marker),
        );
        local.forwarding();
        kill(Pid::from_raw(child.id() as i32), sig).unwrap();
        let status = wait_exit(&mut child, &format!("{label} to exit"));
        let stderr = std::fs::read_to_string(stderr).unwrap();
        assert_eq!(status.code(), Some(128 + sig as i32), "{label}: {stderr}");
        assert!(
            !stderr.contains("Error:") && !stderr.contains("Lost the connection"),
            "{label}: {stderr}"
        );
        local.released();
        assert!(local.listed(name), "{label}: the remote session ended");
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn post_attach_signals_release_the_real_forward() {
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-signal");
        far.own(&name);
        post_attach_signal(
            &far,
            &local,
            &name,
            &["--create", "--headless"],
            Signal::SIGTERM,
            "sigterm",
        );
        post_attach_signal(
            &far,
            &local,
            &name,
            &["--headless"],
            Signal::SIGHUP,
            "sighup",
        );
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture and a graphical desktop"]
    fn graphical_post_attach_sigterm_releases_the_real_forward() {
        assert_graphical();
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-gsignal");
        far.own(&name);
        post_attach_signal(
            &far,
            &local,
            &name,
            &["--create"],
            Signal::SIGTERM,
            "graphical-sigterm",
        );
    }

    /// Toxiproxy in front of the fixture's sshd: the alias reaches the far machine through it.
    const PROXY_API: &str = "127.0.0.1:8474";
    const PROXY_NAME: &str = "sshd";

    /// Switch the proxy on or off. Disabling closes every open connection at once, as a
    /// pulled cable does, and refuses new ones until it is enabled again.
    pub(crate) fn proxy_set_enabled(enabled: bool) {
        use std::io::{Read, Write};
        let body = format!("{{\"enabled\":{enabled}}}");
        let request = format!(
            "POST /proxies/{PROXY_NAME} HTTP/1.1\r\nHost: {PROXY_API}\r\nContent-Type: \
             application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let mut stream = std::net::TcpStream::connect(PROXY_API).unwrap_or_else(|error| {
            panic!("could not reach the toxiproxy API at {PROXY_API}: {error}")
        });
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        let _ = stream.read_to_string(&mut response);
        assert!(
            response.starts_with("HTTP/1.1 200"),
            "toxiproxy refused enabled={enabled}: {response}"
        );
    }

    /// Cut the link while `body` runs, restoring it afterwards even if `body` panics.
    pub(crate) fn with_link_down<T>(body: impl FnOnce() -> T) -> T {
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                proxy_set_enabled(true);
            }
        }
        proxy_set_enabled(false);
        let _restore = Restore;
        body()
    }

    /// Run `script` on the far machine without SSH, for use while the link is cut, and return its
    /// stdout.
    fn far_direct(script: &str) -> String {
        let output = Command::new("docker")
            .args(["exec", "--user", "test", HOST, "sh", "-lc", script])
            .output()
            .unwrap();
        assert!(output.status.success(), "{script}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Whether a launch failed because the far session missed the product's 500 ms liveness deadline,
    /// as any session can on a stalled host. A person would repeat the launch, and so do these tests.
    fn missed_session(error: &str) -> bool {
        error.contains("is unresponsive; refusing to replace it")
    }

    /// The far machine lists `name` exactly once. A listing leaves out a session that misses the
    /// liveness deadline.
    fn assert_listed_once(local: &Local, name: &str) {
        let mut times = 0;
        wait_until("the session to be listed", || {
            times = listed_times(local, name);
            times > 0
        });
        assert_eq!(times, 1, "the session was recreated");
    }

    /// How many sessions named `name` the far machine lists.
    fn listed_times(local: &Local, name: &str) -> usize {
        use yinz_cli::session_picker::Destination;
        let env = yinz_types::envs::EnvironmentVariables::from_data(
            [("PATH".into(), local.path_env())].into(),
        );
        let sessions = yinz_client::remote_sessions::discover(HOST, &AtomicBool::new(false), &env)
            .expect("list sessions through the restored SSH connection");
        sessions
            .iter()
            .filter(|row| {
                matches!(&row.destination, Some(Destination::Remote { host, name: found })
                if host == HOST && found.as_str() == name)
            })
            .count()
    }

    /// The production remote window, display-free, with the launcher's preparation and its
    /// Reattach sharing the settings read once at launch.
    fn recovering_window(
        local: &Local,
        name: &str,
        transport: &str,
    ) -> yinz_native_terminal::ForwardedWindow {
        let settings = format!("remote_transport {transport:?}");
        configured_window(local, name, &settings, Instant::now() + TIMEOUT)
    }

    /// As [`recovering_window`], with `settings` in the `terminal` block and a deadline.
    fn configured_window(
        local: &Local,
        name: &str,
        settings: &str,
        deadline: Instant,
    ) -> yinz_native_terminal::ForwardedWindow {
        loop {
            let limit = deadline.saturating_duration_since(Instant::now());
            match open_recovering_window(local, name, settings, limit.min(TIMEOUT)) {
                Ok(window) => return window,
                Err(error)
                    if missed_session(&format!("{error:#}")) && Instant::now() < deadline =>
                {
                    println!("launching again: {error:#}");
                },
                Err(error) => panic!("{error:#}"),
            }
        }
    }

    fn open_recovering_window(
        local: &Local,
        name: &str,
        settings: &str,
        limit: Duration,
    ) -> anyhow::Result<yinz_native_terminal::ForwardedWindow> {
        use std::sync::{Arc, OnceLock};
        let opts = local.configure_terminal(settings);
        let paths = local.paths();
        let settings = Arc::new(OnceLock::new());
        let reattach =
            crate::native_remote::reattach(&paths, HOST.into(), settings.clone(), tunnel_helper);
        let prepare_opts = opts.clone();
        let session = name.to_owned();
        yinz_native_terminal::ForwardedWindow::start_remote(
            opts,
            yinz_cli::args::TerminalArgs {
                rows: Some(16),
                cols: Some(60),
                ..Default::default()
            },
            HOST.into(),
            Box::new(move |cancelled: &AtomicBool, limit| {
                let (prepared, read) = crate::native_remote::prepare(
                    &paths,
                    &prepare_opts,
                    HOST,
                    Some(&session),
                    false,
                    tunnel_helper,
                    cancelled,
                    limit,
                )?;
                let _ = settings.set(read);
                Ok(prepared)
            }),
            Some(reattach),
            limit,
        )
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn forwarded_window_recovers_after_network_cuts() {
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-recover");
        let script = far.upload("input.py", INPUT);
        far.create(&name, "python3", &[&script]);
        let mut window = recovering_window(&local, &name, "ssh");
        window
            .pump_until("the pane to be ready", TIMEOUT, |w| w.shows("INPUT-READY"))
            .unwrap();
        window.key("a").unwrap();
        window
            .pump_until("the marker", TIMEOUT, |w| w.shows("GOT-61"))
            .unwrap();
        let first = window.forward_socket().unwrap();
        assert_eq!(local.forwards().len(), 1);
        let resized = yinz_types::pane_size::Size { rows: 14, cols: 52 };
        with_link_down(|| {
            window
                .pump_until("the loss", TIMEOUT, |w| w.recovering())
                .unwrap();
            // Input while cut must never reach the session, even after recovery.
            window.resize(resized).unwrap();
            window.key("q").unwrap();
            window.paste("offline").unwrap();
            window
                .pump_until("a failed attempt", TIMEOUT, |w| w.recovery_attempts() >= 2)
                .unwrap();
        });
        window
            .pump_until("the recovery", TIMEOUT, |w| !w.recovering())
            .unwrap();
        assert_eq!(window.session_name(), Some(name.as_str()));
        assert_eq!(window.reported_grid(), Some(resized));
        let (cell_width, cell_height) = window.cell();
        let expected = format!(
            "SIZE-{}x{}-{}x{}",
            resized.rows,
            resized.cols,
            resized.cols * cell_width,
            resized.rows * cell_height
        );
        window
            .pump_until(
                "the pane's grid and pixel size after recovery",
                TIMEOUT,
                |w| w.shows(&expected),
            )
            .unwrap();
        window.key("b").unwrap();
        window
            .pump_until("input after recovery", TIMEOUT, |w| w.shows("BYTES-"))
            .unwrap();
        assert!(
            window.shows("GOT-61"),
            "the marker is gone: not the same session"
        );
        assert_eq!(
            window.row_with("BYTES-").unwrap().trim(),
            "BYTES-2",
            "the pane should have received only a and b, regardless of how SSH split the input"
        );
        for (key, reply) in [
            ("c", format!("\x1b[6;{cell_height};{cell_width}t")),
            (
                "p",
                format!(
                    "\x1b[4;{};{}t",
                    resized.rows * cell_height,
                    resized.cols * cell_width
                ),
            ),
        ] {
            window.key(key).unwrap();
            let marker = format!("GEOMETRY-{}", hex(&reply));
            window
                .pump_until(&marker, TIMEOUT, |w| w.shows(&marker))
                .unwrap();
        }
        window.key("g").unwrap();
        window
            .pump_until("a Kitty and a Sixel image after recovery", TIMEOUT, |w| {
                w.shows("IMAGES-DONE")
                    && w.state().graphics().placements().next().is_some()
                    && w.state().sixels().chunks().next().is_some()
            })
            .unwrap();
        assert_listed_once(&local, &name);
        // Each replaced forward is released: only the adopted one is alive.
        assert!(!first.exists(), "the lost forward kept its socket");
        let current = window.forward_socket().unwrap();
        assert!(current.exists() && current != first);
        assert_eq!(local.client_sockets(), [current]);
        let forwards = local.forwards();
        let alive: Vec<_> = forwards.iter().filter(|pid| !gone(**pid)).collect();
        assert_eq!(alive.len(), 1, "forwards {forwards:?}, alive {alive:?}");
        drop(window);
        local.released();
    }

    fn hex(text: &str) -> String {
        text.bytes().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn forwarded_window_never_recreates_a_killed_session() {
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-killed");
        let script = far.upload("input.py", INPUT);
        far.create(&name, "python3", &[&script]);
        let mut window = recovering_window(&local, &name, "ssh");
        window
            .pump_until("the pane to be ready", TIMEOUT, |w| w.shows("INPUT-READY"))
            .unwrap();
        with_link_down(|| {
            window
                .pump_until("the loss", TIMEOUT, |w| w.recovering())
                .unwrap();
            far_direct(&format!("yinz kill-session {name}"));
        });
        window
            .pump_until("the permanent stop", TIMEOUT, |w| w.exited())
            .unwrap();
        let error = window.error().unwrap();
        assert!(error.contains("does not exist"), "{error}");
        assert!(!window.recovering());
        assert_eq!(
            listed_times(&local, &name),
            0,
            "recovery recreated the session"
        );
        assert_eq!(window.forward_socket(), None);
        drop(window);
        local.released();
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture and a graphical desktop"]
    fn signal_during_recovery_releases_forwards() {
        assert_graphical();
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-rsignal");
        far.create(&name, "sh", &["-c", "echo READY; exec sleep 100000"]);
        let capture = local.root().join("recovery.frames");
        let (mut command, stderr) = local.terminal(
            Mode::Pass,
            &[&name, "--record", capture.to_str().unwrap()],
            "recovery-signal",
        );
        let mut child = command.spawn().unwrap();
        let mut replay = Replay::new();
        watch(
            &mut child,
            &capture,
            &mut replay,
            "the first repaint",
            |r| r.painted(),
        );
        local.forwarding();
        let first = local.forwards()[0];
        with_link_down(|| {
            // The window releases the lost forward and keeps running while it reconnects.
            wait_until("the lost forward to be released", || gone(first));
            assert!(
                child.try_wait().unwrap().is_none(),
                "the window exited on the loss"
            );
            kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).unwrap();
            let status = wait_exit(&mut child, "the signalled window to exit");
            let stderr = std::fs::read_to_string(&stderr).unwrap();
            assert_eq!(status.code(), Some(143), "{stderr}");
            assert!(!stderr.contains("Error:"), "{stderr}");
        });
        local.released();
        assert!(local.listed(&name), "the remote session ended");
    }

    /// Far processes that serve the relay of the session `name`, or that started it.
    fn far_relays(name: &str) -> String {
        // The bracket keeps the shell that runs this out of the result.
        let output = far_output(&format!("pgrep -f '[r]emote-relay .*{name}'; true"), None);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Ends the relays of a session when dropped. The fixture passes on few ports, and a relay whose
    /// client cannot tell it to end keeps one for 10 minutes.
    struct EndRelays<'a>(&'a str);

    impl Drop for EndRelays<'_> {
        fn drop(&mut self) {
            let _ = far_output(
                &format!("pkill -f '[r]emote-relay .*{}'; true", self.0),
                None,
            );
        }
    }

    /// The local ends of this client's tunnels.
    fn helpers(local: &Local) -> Vec<sysinfo::Pid> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let sockets = local.tunnels();
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cmd(UpdateKind::Always)
                .without_tasks(),
        );
        let processes = system.processes().iter();
        processes
            .filter(|(_, process)| {
                let args = process.cmd();
                args.iter().any(|arg| arg == "remote-tunnel")
                    && args.iter().any(|arg| Path::new(arg).starts_with(&sockets))
            })
            .map(|(pid, _)| *pid)
            .collect()
    }

    /// No end of any tunnel to the session `name` is left. The relay's own limit without a client
    /// is 30 s, so it has to be told.
    fn tunnel_released(local: &Local, name: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        assert_eq!(helpers(local), []);
        while !far_relays(name).is_empty() {
            assert!(Instant::now() < deadline, "the far relay was not released");
        }
        local.released();
    }

    /// UDP ports held on the far machine while this lives.
    struct HeldPorts(Child);

    impl HeldPorts {
        fn new(last: u16) -> Self {
            use std::io::BufRead;
            let script = format!(
                "import resource, socket, sys, time\n\
                 resource.setrlimit(resource.RLIMIT_NOFILE, (2048, 2048))\n\
                 held = []\n\
                 for port in range(60000, {last} + 1):\n\
                 \x20   while True:\n\
                 \x20       holder = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)\n\
                 \x20       try:\n\
                 \x20           holder.bind((\"0.0.0.0\", port))\n\
                 \x20           break\n\
                 \x20       except OSError:\n\
                 \x20           holder.close()\n\
                 \x20           time.sleep(0.1)\n\
                 \x20   held.append(holder)\n\
                 print(\"held\", flush=True)\n\
                 sys.stdin.read()\n"
            );
            let child = Command::new(shim())
                .args([HOST, &format!("exec python3 -c {}", quote(&script))])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut held = Self(child);
            let mut line = String::new();
            std::io::BufReader::new(held.0.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line, "held\n");
            held
        }
    }

    impl Drop for HeldPorts {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            let _ = self.0.wait();
        }
    }

    const LAST_RELAY_PORT: u16 = 61000;

    /// Leaves the far relays only a port that nothing passes on, and holds the same port here, so that
    /// a helper gets no answer. Relays that other tests run on this host take the lowest free port,
    /// and one of them would refuse the helper at once.
    struct BlockedUdp {
        _far: HeldPorts,
        _here: std::net::UdpSocket,
    }

    impl BlockedUdp {
        fn new() -> Self {
            Self {
                _far: HeldPorts::new(LAST_RELAY_PORT - 1),
                _here: std::net::UdpSocket::bind(("127.0.0.1", LAST_RELAY_PORT)).unwrap(),
            }
        }
    }

    /// Attach the spawned binary to `name`, check the transport while it shows the session, and
    /// detach. `fallback` is a part of the logged reason for SSH forwarding, if that is expected.
    fn attach_and_detach(
        local: &Local,
        name: &str,
        mode: Mode,
        create: bool,
        label: &str,
        fallback: Option<&str>,
    ) {
        let capture = local.root().join(format!("{label}.frames"));
        let mut args = vec![name, "--headless", "--record", capture.to_str().unwrap()];
        args.extend(create.then_some("--create"));
        let deadline = Instant::now() + TIMEOUT;
        let (mut child, stderr) = loop {
            let (mut command, stderr) = local.terminal(mode, &args, label);
            let mut child = command.spawn().unwrap();
            wait_until("the first repaint, or an early exit", || {
                child.try_wait().unwrap().is_some() || capture.exists()
            });
            let ended = child.try_wait().unwrap().is_some();
            let error = std::fs::read_to_string(&stderr).unwrap();
            if !(ended && missed_session(&error) && Instant::now() < deadline) {
                break (child, stderr);
            }
            println!("launching again: {error}");
        };
        let mut replay = Replay::new();
        watch(
            &mut child,
            &capture,
            &mut replay,
            "the first repaint",
            |r| r.painted(),
        );
        let marker = format!("MARK-{label}");
        far(
            &format!(
                "yinz --session {name} action write-chars {}",
                quote(&format!("echo {}{}\n", &marker[..5], &marker[5..]))
            ),
            None,
        );
        watch(
            &mut child,
            &capture,
            &mut replay,
            "the far-side marker",
            |r| r.shows(&marker),
        );
        local.forwarding();
        let through_ssh = usize::from(fallback.is_some());
        let logged = local.fallback();
        assert_eq!(local.forwards().len(), through_ssh, "{logged:?}");
        assert_eq!(helpers(local).len(), 1 - through_ssh, "{logged:?}");
        assert_eq!(logged.is_some(), fallback.is_some(), "{logged:?}");
        if let (Some(line), Some(reason)) = (logged, fallback) {
            assert!(line.contains(HOST) && line.contains(reason), "{line}");
        }
        // On the far side, because the local command would use a forward of its own.
        far(&format!("yinz --session {name} action detach"), None);
        let status = wait_exit(&mut child, "the detached client to exit");
        assert!(
            status.success(),
            "{status}: {}",
            std::fs::read_to_string(stderr).unwrap()
        );
        assert_eq!(local.forwards().len(), through_ssh);
        tunnel_released(local, name);
        assert!(local.listed(name), "{label}: the remote session ended");
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_create_attach_detach_and_reattach() {
        let far = Far::new();
        let local = Local::new();
        local.configure("quic");
        let name = unique("ynt-quic");
        far.own(&name);
        attach_and_detach(&local, &name, Mode::Pass, true, "create", None);
        attach_and_detach(&local, &name, Mode::Pass, false, "reattach", None);
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_type_and_resize_in_a_window() {
        let far = Far::new();
        let local = Local::new();
        let name = unique("ynt-quic-input");
        let script = far.upload("input.py", INPUT);
        far.create(&name, "python3", &[&script]);
        let mut window = recovering_window(&local, &name, "quic");
        window
            .pump_until("the pane to be ready", TIMEOUT, |w| w.shows("INPUT-READY"))
            .unwrap();
        assert_eq!(helpers(&local).len(), 1);
        window.key("a").unwrap();
        window
            .pump_until("the key", TIMEOUT, |w| w.shows("GOT-61"))
            .unwrap();
        window
            .resize(yinz_types::pane_size::Size { rows: 20, cols: 70 })
            .unwrap();
        window
            .pump_until("the resize", TIMEOUT, |w| w.shows("SIZE-20x70"))
            .unwrap();
        drop(window);
        assert_eq!(local.forwards(), Vec::<i32>::new());
        tunnel_released(&local, &name);
    }

    /// End the tunnel of an attached window with `lose`, which gets the session's name, and expect
    /// the same session again through a new tunnel.
    fn quic_recovers_from(label: &str, lose: impl FnOnce(&Local, &str)) {
        let far = Far::new();
        let local = Local::new();
        let name = unique(label);
        let script = far.upload("input.py", INPUT);
        far.create(&name, "python3", &[&script]);
        let _relays = EndRelays(&name);
        let mut window = recovering_window(&local, &name, "quic");
        window
            .pump_until("the pane to be ready", TIMEOUT, |w| w.shows("INPUT-READY"))
            .unwrap();
        window.key("a").unwrap();
        window
            .pump_until("the marker", TIMEOUT, |w| w.shows("GOT-61"))
            .unwrap();
        let first = window.forward_socket().unwrap();
        lose(&local, &name);
        window
            .pump_until("the recovery", TIMEOUT, |w| {
                !w.recovering() && w.forward_socket().is_some_and(|socket| socket != first)
            })
            .unwrap();
        // The pane counts what it has received since it started.
        window.key("b").unwrap();
        window
            .pump_until("input after recovery", TIMEOUT, |w| w.shows("BYTES-"))
            .unwrap();
        assert_eq!(window.row_with("BYTES-").unwrap().trim(), "BYTES-2");
        assert!(window.shows("GOT-61"));
        assert_listed_once(&local, &name);
        assert_eq!(local.forwards(), Vec::<i32>::new(), "SSH took over");
        wait_until("the lost local end to be released", || {
            !first.exists() && helpers(&local).len() == 1
        });
        drop(window);
        assert_eq!(helpers(&local), []);
        local.released();
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_recovers_after_the_helper_is_killed() {
        quic_recovers_from("ynt-quic-helper", |local, _| {
            let helpers = helpers(local);
            assert_eq!(helpers.len(), 1);
            kill(Pid::from_raw(helpers[0].as_u32() as i32), Signal::SIGKILL).unwrap();
        });
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_recovers_after_the_relay_is_stopped() {
        quic_recovers_from("ynt-quic-relay", |_, name| {
            far(&format!("pkill -TERM -f '[r]emote-relay .*{name}'"), None);
        });
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_blocked_udp_uses_one_ssh_forward() {
        let far = Far::new();
        let local = Local::new();
        local.configure("quic");
        let name = unique("ynt-quic-udp");
        far.create(&name, "sh", &["-i"]);
        let _blocked = BlockedUdp::new();
        let reason = Some("did not answer within 3s");
        attach_and_detach(&local, &name, Mode::Pass, false, "blocked", reason);
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_without_a_free_port_uses_one_ssh_forward() {
        let far = Far::new();
        let local = Local::new();
        local.configure("quic");
        let name = unique("ynt-quic-port");
        far.create(&name, "sh", &["-i"]);
        let _held = HeldPorts::new(LAST_RELAY_PORT);
        let reason = Some("no port for a QUIC relay");
        attach_and_detach(&local, &name, Mode::Pass, false, "full", reason);
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_on_an_older_host_uses_one_ssh_forward() {
        let far = Far::new();
        let local = Local::new();
        local.configure("quic");
        let name = unique("ynt-quic-older");
        far.create(&name, "sh", &["-i"]);
        let reason = Some("has no QUIC relay");
        attach_and_detach(&local, &name, Mode::Older, false, "older", reason);
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_cancelled_during_the_helpers_attempt_leaves_nothing() {
        let far = Far::new();
        let local = Local::new();
        local.configure("quic");
        let name = unique("ynt-quic-cancel");
        far.create(&name, "sh", &["-i"]);
        // The helper then tries for 3 s.
        let _blocked = BlockedUdp::new();
        let (mut command, stderr) = local.terminal(Mode::Pass, &[&name, "--headless"], "cancel");
        let mut child = command.spawn().unwrap();
        wait_until("the helper to start", || !helpers(&local).is_empty());
        kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).unwrap();
        let status = wait_exit(&mut child, "the cancelled run to exit");
        let stderr = std::fs::read_to_string(stderr).unwrap();
        assert_eq!(status.code(), Some(143), "{stderr}");
        assert_eq!(local.forwards(), Vec::<i32>::new(), "SSH took over");
        tunnel_released(&local, &name);
        assert!(local.listed(&name), "the remote session ended");
    }

    /// Appends what its terminal receives to a file, and keeps one screen with all of that and with
    /// the contents of another file. A resize can move the top of a cleared screen out of view, so it
    /// draws again after one, as a full-screen program does.
    const MIRROR: &str = r#"import os, select, sys, tty
root = sys.argv[1]
tty.setraw(0)
record = os.open(root + "/record", os.O_WRONLY | os.O_CREAT | os.O_APPEND)
typed, drawn = b"", None
while True:
    with open(root + "/state", "rb") as file:
        state = file.read()
    if drawn != (typed, state, os.get_terminal_size(1)):
        drawn = (typed, state, os.get_terminal_size(1))
        os.write(1, b"\033[H\033[2JTYPED=" + typed + b".\r\nSTATE=" + state + b".\r\n")
    if select.select([0], [], [], 0.1)[0]:
        data = os.read(0, 1024)
        if not data:
            break
        os.write(record, data)
        typed += data
"#;

    /// A far session that runs [`MIRROR`]. The test looks at it and changes its state without the
    /// link.
    struct Mirror {
        name: String,
        root: String,
        /// The process that serves the session.
        server: String,
    }

    impl Mirror {
        fn create(far: &Far, label: &str) -> Self {
            let name = unique(label);
            let script = far.upload("mirror.py", MIRROR);
            far.upload("state", "old");
            far.create(&name, "python3", &[&script, &far.root]);
            let mut mirror = Self {
                name,
                root: far.root.clone(),
                server: String::new(),
            };
            mirror.server = mirror.servers();
            assert_eq!(mirror.server.lines().count(), 1, "{:?}", mirror.server);
            mirror
        }

        fn servers(&self) -> String {
            far_direct(&format!(
                "pgrep -f '[y]inz --server .*/{}( |$)'; true",
                self.name
            ))
        }

        fn relays(&self) -> String {
            far_direct(&format!("pgrep -f '[r]emote-relay .*{}'; true", self.name))
        }

        fn set_state(&self, state: &str) {
            let root = &self.root;
            far_direct(&format!(
                "printf %s {state} > {root}/state.part && mv {root}/state.part {root}/state"
            ));
        }

        /// Every byte the pane has received.
        fn record(&self) -> String {
            far_direct(&format!("cat {}/record", self.root))
        }
    }

    fn type_text(window: &mut yinz_native_terminal::ForwardedWindow, text: &str) {
        for key in text.chars() {
            window.key(&key.to_string()).unwrap();
        }
    }

    /// Pump `window` until `done`, or fail with what it shows.
    fn pump(
        window: &mut yinz_native_terminal::ForwardedWindow,
        what: &str,
        limit: Duration,
        done: impl FnMut(&yinz_native_terminal::ForwardedWindow) -> bool,
    ) {
        let Err(error) = window.pump_until(what, limit, done) else {
            return;
        };
        let size = window.state().size();
        let screen: Vec<String> = (0..size.rows)
            .map(|row| {
                let cells =
                    (0..size.cols).map(|col| window.state().screen().cell(row, col).character());
                cells.collect::<String>().trim_end().to_owned()
            })
            .collect();
        panic!(
            "{error:#}; recovering {}, attempts {}, out of contact {}, error {:?}, screen:\n{}",
            window.recovering(),
            window.recovery_attempts(),
            window.out_of_contact(),
            window.error(),
            screen.join("\n").trim_end()
        );
    }

    /// The one local end of `local`'s tunnel.
    fn helper(local: &Local) -> sysinfo::Pid {
        let helpers = helpers(local);
        assert_eq!(helpers.len(), 1, "{helpers:?}");
        helpers[0]
    }

    /// The outage that the tunnel is for: longer than SSH lasts, on a slow link that comes back with
    /// another client address. The window keeps its tunnel, and no input is lost or repeated.
    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_window_survives_a_cut_and_a_new_address_on_a_slow_link() {
        /// SSH gives up after 60 s.
        const CUT: Duration = Duration::from_secs(75);
        /// Recovery takes about a second here. Quinn's own controller would need minutes.
        const RESUME: Duration = Duration::from_secs(15);
        let _lease = fixture();
        let far = Far::new();
        let local = Local::new();
        let mirror = Mirror::create(&far, "ynt-quic-cut");
        let _relays = EndRelays(&mirror.name);
        let switch = local.switch();
        // After everything that cleans up over SSH, so that the link is clean again before that.
        let mut link = LinkProfile::apply(&repo(), Profile::Rtt150).unwrap();
        let mut window = recovering_window(&local, &mirror.name, "quic");
        pump(&mut window, "the session's screen", TIMEOUT, |w| {
            w.shows("STATE=old.")
        });
        type_text(&mut window, "one-");
        pump(&mut window, "the typed text", TIMEOUT, |w| {
            w.shows("TYPED=one-.")
        });
        let ends = |window: &yinz_native_terminal::ForwardedWindow| {
            (
                window.forward_socket().unwrap(),
                helper(&local),
                mirror.relays(),
            )
        };
        let before = ends(&window);
        assert_eq!(before.2.lines().count(), 1, "relays {:?}", before.2);

        // On its way, or waiting to be sent again, when the link goes.
        type_text(&mut window, "two-");
        link.set(Profile::Cut).unwrap();
        let cut = Instant::now();
        pump(&mut window, "the contact notice", TIMEOUT, |w| {
            w.out_of_contact()
        });
        // Nothing has arrived for 3 s, so nothing is on its way any more.
        let through_first = switch.returned(0);
        let received = mirror.record();
        type_text(&mut window, "three-");
        mirror.set_state("new");
        pump(&mut window, "the end of the cut", CUT + TIMEOUT, |w| {
            assert!(!w.recovering(), "the window gave the tunnel up");
            cut.elapsed() >= CUT
        });
        assert!(window.out_of_contact());
        assert!(!window.shows("STATE=new."), "the cut leaks");
        assert_eq!(mirror.record(), received, "the cut leaks");
        assert_eq!(switch.returned(0), through_first, "the cut leaks");
        assert_eq!(switch.returned(1), 0);

        switch.move_to(1);
        link.set(Profile::Rtt150).unwrap();
        let restored = Instant::now();
        pump(
            &mut window,
            "the current screen after the cut",
            RESUME,
            |w| w.shows("STATE=new.") && w.shows("TYPED=one-two-three-."),
        );
        println!(
            "the window showed the current screen and all input {:.2} s after a cut of {:.0} s",
            restored.elapsed().as_secs_f64(),
            (restored - cut).as_secs_f64()
        );
        pump(&mut window, "the contact notice to go", RESUME, |w| {
            !w.out_of_contact()
        });
        type_text(&mut window, "four-");
        pump(&mut window, "input after the cut", RESUME, |w| {
            w.shows("TYPED=one-two-three-four-.")
        });
        // The relay sent to the old address until it heard from the new one. It no longer does.
        let (through_second, late) = (switch.returned(1), switch.discarded(0));
        type_text(&mut window, "five-");
        pump(&mut window, "input at the new address", RESUME, |w| {
            w.shows("TYPED=one-two-three-four-five-.")
        });
        assert!(
            switch.returned(1) > through_second,
            "the address is not new"
        );
        assert_eq!(
            switch.discarded(0),
            late,
            "the relay still uses the old address"
        );
        assert_eq!(switch.returned(0), through_first);

        assert_eq!(mirror.record(), "one-two-three-four-five-");
        assert_eq!(ends(&window), before, "the tunnel was replaced");
        assert_eq!(window.recovery_attempts(), 0);
        assert_eq!(local.forwards(), Vec::<i32>::new(), "SSH took over");
        assert_eq!(mirror.servers(), mirror.server);
        // So that the close that tells the relay to end is not lost.
        link.set(Profile::Clean).unwrap();
        drop(window);
        tunnel_released(&local, &mirror.name);
    }

    /// Reads a line that the terminal echoes, then one that it does not, and records both.
    const ECHO_THEN_SECRET: &str = r#"record=$1
printf 'READY\n> '
IFS= read -r line
printf '%s\n' "$line" >> "$record"
printf 'Password: '
IFS= read -rs secret
printf '%s\n' "$secret" >> "$record"
printf '\nDONE\n'
exec sleep 100000
"#;

    fn verify_transport(local: &Local, transport: &str) -> Result<usize, &'static str> {
        let (tunnels, forwards) = match transport {
            "quic" => (1, 0),
            _ => (0, 1),
        };
        let actual_tunnels = helpers(local).len();
        let actual_forwards = local.forwards().len();
        if transport == "quic" && actual_tunnels == 0 {
            return Err(if actual_forwards == 0 {
                "no QUIC helper visible and no SSH forward recorded"
            } else {
                "SSH forwarding replaced QUIC"
            });
        }
        assert_eq!(actual_tunnels, tunnels, "tunnels over {transport}");
        assert_eq!(actual_forwards, forwards, "forwards over {transport}");
        Ok(forwards)
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_continuous_typing_during_a_flood() {
        crate::tests::native_pacing_ssh::sequential_ssh::flood(true);
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_continuous_typing_during_image_transfer() {
        crate::tests::native_pacing_ssh::sequential_ssh::image_transfer(true);
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_continuous_typing() {
        continuous_typing(Profile::Rtt150);
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn quic_continuous_typing_zeus() {
        continuous_typing(Profile::Zeus);
    }

    fn continuous_typing(profile: Profile) {
        let _lease = fixture();
        let far = Far::new();
        let script = far.upload("echo.sh", ECHO_THEN_SECRET);
        for switched in [false, true] {
            let screens = [true, false].map(|setting| {
                let mut attempt = 1;
                loop {
                    match continuous_run(&far, &script, profile, switched, setting) {
                        Ok(screen) => break screen,
                        Err(reason) if attempt < 3 => {
                            println!("QUIC setup attempt {attempt} failed ({reason}), retrying");
                            attempt += 1;
                        },
                        Err(reason) => panic!(
                            "QUIC setup failed after {attempt} attempts \
                             ({profile:?}, switched={switched}, predictive_echo={setting}): {reason}"
                        ),
                    }
                }
            });
            assert!(
                screens[0] == screens[1],
                "prediction changed the final screen"
            );
        }
    }

    fn continuous_run(
        far: &Far,
        script: &str,
        profile: Profile,
        switched: bool,
        setting: bool,
    ) -> Result<Vec<String>, &'static str> {
        const WARM: &str = "abcdefgh";
        const LINE: &str = "ijklmnopqrstuvwxyzabcdefghijklmnopqr";
        const CADENCE: Duration = Duration::from_millis(50);
        let name = unique("ynt-continuous");
        let record = format!("{}/record-{name}", far.root);
        far.create(&name, "bash", &[script, &record]);
        let _relay = EndRelays(&name);
        let local = Local::new();
        let initial = if switched { Profile::Clean } else { profile };
        let mut link = LinkProfile::apply(&repo(), initial).unwrap();
        let settings = format!("remote_transport \"quic\"\n    predictive_echo {setting}");
        let mut window = configured_window(&local, &name, &settings, Instant::now() + TIMEOUT);
        window
            .pump_until("prompt", TIMEOUT, |w| w.shows("> "))
            .unwrap();
        // A prompt can also arrive over SSH after a failed QUIC bootstrap.
        // Discard only invalid setups, never retry a measured run.
        assert_eq!(window.recovery_attempts(), 0);
        verify_transport(&local, "quic")?;
        let mut prompt = String::from("> ");
        if switched {
            for key in WARM.chars() {
                prompt.push(key);
                window.key(&key.to_string()).unwrap();
                window
                    .pump_until("warm echo", TIMEOUT, |w| w.shows(&prompt))
                    .unwrap();
            }
            // A slow Clean sample invalidates the setup. Start a fresh window so
            // both settings still have exactly eight warm keys on the measured line.
            if setting && window.prediction_status().0 != WARM.len() {
                return Err("slow or missing Clean echo sample");
            }
            link.set(profile).unwrap();
        }

        let prefix = |rows: Vec<String>| {
            rows.iter()
                .filter_map(|row| row.split_once(&prompt))
                .map(|(_, tail)| {
                    tail.bytes()
                        .zip(LINE.bytes())
                        .take_while(|(a, b)| a == b)
                        .count()
                })
                .max()
                .unwrap_or_default()
        };
        let observe = |trace: &mut Trace, w: &ForwardedWindow| {
            trace.observe(
                Instant::now(),
                prefix(w.drawn_rows()),
                prefix(w.applied_rows()),
            )
        };
        let mut trace = Trace::default();
        let start = Instant::now();
        for index in 0..LINE.len() {
            if index > 0 {
                window
                    .pump_to(start + CADENCE * index as u32, |w| {
                        observe(&mut trace, w);
                    })
                    .unwrap();
            }
            let pressed = Instant::now();
            window.key(&LINE[index..index + 1]).unwrap();
            trace.press(pressed, window.prediction_status().1);
            observe(&mut trace, &window);
        }
        window
            .pump_until("full echoed line", TIMEOUT, |w| observe(&mut trace, w))
            .unwrap();
        assert!(window.drawn_rows() == window.applied_rows());
        verify_transport(&local, "quic").unwrap();
        window.enter().unwrap();
        window
            .pump_until("password prompt", TIMEOUT, |w| w.shows("Password: "))
            .unwrap();
        window.enter().unwrap();
        window
            .pump_until("completion", TIMEOUT, |w| w.shows("DONE"))
            .unwrap();
        let screen = window.applied_rows();
        assert!(window.drawn_rows() == screen);
        assert_eq!(window.recovery_attempts(), 0);
        link.set(Profile::Clean).unwrap();
        drop(window);
        tunnel_released(&local, &name);
        let warm = if switched { WARM } else { "" };
        assert!(
            far_direct(&format!("cat {record}")) == format!("{warm}{LINE}\n\n"),
            "remote input differed"
        );
        trace.report(profile, switched, setting);
        Ok(screen)
    }

    /// Type the same keys on a slow link with `predictive_echo` on and off. With it, each key after
    /// the first echoed one is drawn before any answer. Nothing is ever drawn of a password.
    ///
    /// Loss is random, so this checks the order of events and only prints how long they took.
    fn predicted_text_over(transport: &str) {
        const LINE: &str = "predictedtextonaslowlink";
        const SECRET: &str = "hunter";
        /// Ends a slow run here, where it reports its screen and cleans up, before nextest's limit.
        const LIMIT: Duration = Duration::from_secs(240);
        let started = Instant::now();
        let _lease = fixture();
        let far = Far::new();
        let script = far.upload("echo.sh", ECHO_THEN_SECRET);
        let runs = [true, false].map(|setting| {
            let name = unique("ynt-predict");
            let record = format!("{}/record-{setting}", far.root);
            far.create(&name, "bash", &[&script, &record]);
            (setting, name, record, Local::new())
        });
        let _relays = [EndRelays(&runs[0].1), EndRelays(&runs[1].1)];
        // After everything that cleans up over SSH, so that the link is clean again before that.
        let mut link = LinkProfile::apply(&repo(), Profile::Rtt150).unwrap();
        let deadline = Instant::now() + LIMIT;
        let left = || TIMEOUT.min(deadline.saturating_duration_since(Instant::now()));
        let has = |rows: &[String], text: &str| rows.iter().any(|row| row.contains(text));

        let results = runs.each_ref().map(|(setting, name, record, local)| {
            link.set(Profile::Rtt150).unwrap();
            let settings =
                format!("remote_transport {transport:?}\n    predictive_echo {setting}");
            let mut window = configured_window(local, name, &settings, deadline);
            pump(&mut window, "the prompt", left(), |w| w.shows("> "));
            let forwards = verify_transport(local, transport).unwrap();

            let mut times = Vec::new();
            for end in 1..=LINE.len() {
                let typed = format!("> {}", &LINE[..end]);
                let pressed = Instant::now();
                window.key(&LINE[end - 1..end]).unwrap();
                let early = has(&window.drawn_rows(), &typed);
                let mut drawn = early.then(|| pressed.elapsed());
                assert!(!window.shows(&typed), "{typed:?} was answered too early");
                // The first key has to show that the terminal echoes.
                assert_eq!(early, *setting && end > 1, "{typed:?}, setting {setting}");
                pump(&mut window, "the echo", left(), |w| {
                    if drawn.is_none() && has(&w.drawn_rows(), &typed) {
                        drawn = Some(pressed.elapsed());
                    }
                    w.shows(&typed)
                });
                if end > 1 {
                    times.push(drawn.unwrap());
                }
            }
            times.sort();
            let median = times[times.len() / 2];

            window.enter().unwrap();
            pump(&mut window, "the password prompt", left(), |w| {
                w.shows("Password: ")
            });
            let hidden = |w: &yinz_native_terminal::ForwardedWindow| {
                assert_eq!(w.drawn_rows(), w.applied_rows(), "text of a password was drawn");
            };
            for key in SECRET.chars() {
                window.key(&key.to_string()).unwrap();
                // Longer than the round trip, so that the session's answers arrive in between.
                let typed = Instant::now();
                pump(&mut window, "the next key's turn", left(), |w| {
                    hidden(w);
                    typed.elapsed() >= Duration::from_millis(200)
                });
            }
            window.enter().unwrap();
            pump(&mut window, "the end of the input", left(), |w| {
                hidden(w);
                w.shows("DONE")
            });
            let screen = window.applied_rows();
            assert_eq!(window.recovery_attempts(), 0);
            assert_eq!(local.forwards().len(), forwards, "forwards over {transport}");
            // So that the close that tells a relay to end is not lost.
            link.set(Profile::Clean).unwrap();
            drop(window);
            tunnel_released(local, name);
            let recorded = far_direct(&format!("cat {record}"));
            println!(
                "{transport}, predictive_echo {setting}: a key was drawn after a median of {:.2} ms \
                 ({:.2} to {:.2} ms, {} keys)",
                median.as_secs_f64() * 1000.0,
                times[0].as_secs_f64() * 1000.0,
                times[times.len() - 1].as_secs_f64() * 1000.0,
                times.len()
            );
            (screen, recorded)
        });
        assert_eq!(results[0].1, format!("{LINE}\n{SECRET}\n"));
        assert_eq!(results[0], results[1], "the setting changed the session");
        println!(
            "{transport}: the whole test took {:.1} s",
            started.elapsed().as_secs_f64()
        );
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn predicted_text_over_ssh() {
        predicted_text_over("ssh");
    }

    #[test]
    #[ignore = "requires the Docker SSH fixture"]
    fn predicted_text_over_quic() {
        predicted_text_over("quic");
    }

    /// An outage past the limit of 10 minutes, which both ends keep by themselves. Nothing shortens
    /// it here, so the test takes about 11 minutes.
    #[test]
    #[ignore = "requires the Docker SSH fixture and takes about 11 minutes"]
    fn quic_window_recovers_over_ssh_after_an_outage_past_the_relays_limit() {
        let _lease = fixture();
        let far = Far::new();
        let local = Local::new();
        let mirror = Mirror::create(&far, "ynt-quic-long");
        let _relays = EndRelays(&mirror.name);
        // After everything that cleans up over SSH, so that the link is clean again before that.
        let mut link = LinkProfile::apply(&repo(), Profile::Rtt150).unwrap();
        let mut window = recovering_window(&local, &mirror.name, "quic");
        pump(&mut window, "the session's screen", TIMEOUT, |w| {
            w.shows("STATE=old.")
        });
        type_text(&mut window, "before-");
        pump(&mut window, "the typed text", TIMEOUT, |w| {
            w.shows("TYPED=before-.")
        });
        let socket = window.forward_socket().unwrap();
        let lost_helper = helper(&local);
        let relay = mirror.relays();
        assert_eq!(relay.lines().count(), 1, "relays {relay:?}");

        link.set(Profile::Cut).unwrap();
        let cut = Instant::now();
        pump(&mut window, "the contact notice", TIMEOUT, |w| {
            w.out_of_contact()
        });
        println!(
            "the window noticed {:.1} s into the outage",
            cut.elapsed().as_secs_f64()
        );
        type_text(&mut window, "lost-");
        mirror.set_state("new");
        // The first attempt starts in the same turn as the loss, so only a count from before that
        // turn can show an earlier one.
        let mut attempts_while_attached = 0;
        pump(
            &mut window,
            "the window to give up",
            Duration::from_secs(660),
            |w| {
                if !w.recovering() {
                    attempts_while_attached = attempts_while_attached.max(w.recovery_attempts());
                }
                w.recovering()
            },
        );
        let gave_up = cut.elapsed();
        println!(
            "the window gave up {:.1} s into the outage",
            gave_up.as_secs_f64()
        );
        assert!(
            gave_up >= Duration::from_secs(590),
            "the window gave up after {gave_up:?}"
        );
        assert_eq!(attempts_while_attached, 0);
        // No close can reach it, and no new one can be started.
        pump(&mut window, "the relay to end by itself", TIMEOUT, |_| {
            mirror.relays().is_empty()
        });
        println!(
            "the relay was gone {:.1} s into the outage",
            cut.elapsed().as_secs_f64()
        );
        pump(&mut window, "a failed attempt", TIMEOUT, |w| {
            w.recovery_attempts() >= 2
        });
        assert!(window.recovering());
        assert_eq!(mirror.record(), "before-", "the cut leaks");

        link.set(Profile::Rtt150).unwrap();
        let restored = Instant::now();
        pump(&mut window, "the recovery", TIMEOUT, |w| !w.recovering());
        println!(
            "the window was attached again {:.1} s after the link returned, in attempt {}",
            restored.elapsed().as_secs_f64(),
            window.recovery_attempts()
        );
        pump(
            &mut window,
            "the current screen after the outage",
            TIMEOUT,
            |w| w.shows("STATE=new.") && w.shows("TYPED=before-."),
        );
        type_text(&mut window, "after-");
        pump(&mut window, "input after the outage", TIMEOUT, |w| {
            w.shows("TYPED=before-after-.")
        });

        assert_eq!(mirror.record(), "before-after-");
        assert_ne!(window.forward_socket().unwrap(), socket);
        wait_until("the lost local end to be released", || {
            !socket.exists() && helpers(&local).len() == 1
        });
        assert_ne!(helper(&local), lost_helper);
        let relays = mirror.relays();
        assert_eq!(relays.lines().count(), 1, "relays {relays:?}");
        assert_ne!(relays, relay);
        assert_eq!(local.forwards(), Vec::<i32>::new(), "SSH took over");
        assert_eq!(window.session_name(), Some(mirror.name.as_str()));
        assert_eq!(mirror.servers(), mirror.server, "the session was replaced");
        assert_listed_once(&local, &mirror.name);
        // So that the close that tells the relay to end is not lost.
        link.set(Profile::Clean).unwrap();
        drop(window);
        tunnel_released(&local, &mirror.name);
    }
}

#[path = "native_inventory_ssh.rs"]
mod inventory_ssh;
