//! Process-level acceptance: stdin, JSON, live background services, and installation.
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Output, Stdio},
};
use yinz_test_support::Watched;
use yinz_types::plugin_data::{DataRows, DataValue, FetchRequest, Mutation, Pred};

fn integer(value: Option<&DataValue>) -> i64 {
    match value {
        Some(DataValue::Int(value)) => *value,
        _ => panic!("expected integer: {value:?}"),
    }
}
fn command(dir: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_yinz"));
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "YINZ_SOCKET_DIR",
        "TMPDIR",
    ] {
        cmd.env(key, dir);
    }
    for key in ["YINZ", "YINZ_SESSION_NAME", "YINZ_PANE_ID", "YINZ_PANE_REF"] {
        cmd.env_remove(key);
    }
    cmd.arg("--data-dir")
        .arg(dir.join("yinz"))
        .current_dir(dir)
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}
fn success(out: Output) -> Value {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("exactly one JSON value")
}
#[test]
fn plugins_docs_navigation_and_skill_commands() {
    let directory = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| command(directory.path()).args(args).output().unwrap();
    let index = success(run(&["plugins", "docs"]));
    assert_eq!(index, success(run(&["plugins", "docs", "index"])));
    assert_eq!(index["section"], "index");
    let sections = index["content"]
        .as_str()
        .unwrap()
        .lines()
        .map(|l| l.split_once(':').unwrap().0)
        .collect::<Vec<_>>();
    assert_eq!(
        sections,
        [
            "guide",
            "runners",
            "sdk",
            "protocol",
            "testing",
            "repositories"
        ]
    );
    let invalid = run(&["plugins", "docs", "unknown"]);
    assert!(!invalid.status.success());
    let help = run(&["plugins", "docs", "--help"]);
    assert!(help.status.success());
    for section in sections {
        assert!(String::from_utf8_lossy(&invalid.stderr).contains(section));
        assert!(String::from_utf8_lossy(&help.stdout).contains(section));
        let value = success(run(&["plugins", "docs", section]));
        assert_eq!(value["section"], section);
        let content = value["content"].as_str().unwrap();
        let (source, count) = match section {
            "runners" => (include_str!("../../docs/PLUGIN_RUNNERS.md"), 4),
            "sdk" => (include_str!("../../docs/PLUGIN_SDK.md"), 0),
            "protocol" => (include_str!("../../docs/PLUGIN_PROTOCOL.md"), 0),
            "testing" => (include_str!("../../docs/PLUGIN_TESTING.md"), 0),
            "repositories" => (include_str!("../../docs/GIT_PLUGINS.md"), 0),
            "guide" => (include_str!("../../docs/PLUGINS.md"), 1),
            _ => unreachable!(),
        };
        if section == "guide" {
            assert!(content.starts_with(source));
            for link in ["docs runners", "docs sdk", "Rust clock files"] {
                assert!(content.contains(link));
            }
        } else {
            assert_eq!(content, source);
        }
        let mut parsed = 0;
        for fence in content.split("```kdl\n").skip(1) {
            let body = fence.split_once("```").unwrap().0;
            if body
                .lines()
                .any(|l| l.trim_start().starts_with("runner \""))
            {
                yinz_config::plugin_manifest::parse_manifest(Path::new("plugin.kdl"), body)
                    .unwrap();
                parsed += 1;
            }
        }
        assert_eq!(parsed, count, "{section}");
    }

    let skill = include_str!("../../assets/skills/yinz-plugins/SKILL.md");
    assert_eq!(
        run(&["skills", "show", "yinz-plugins"]).stdout,
        skill.as_bytes()
    );
    let panel = "file:///absolute/path/panel/plugin.kdl";
    let manifest_commands = skill
        .split_once("## Manifest plugins\n")
        .unwrap()
        .1
        .split_once("## Steel Scheme\n")
        .unwrap()
        .0
        .lines()
        .filter_map(|line| line.strip_prefix("yinz --session main plugins "))
        .collect::<Vec<_>>();
    assert_eq!(
        manifest_commands,
        [
            format!("start {panel}"),
            "list --running --json".to_owned(),
            format!("stop {panel}"),
        ]
    );
    let mut commands = 0;
    for line in skill
        .lines()
        .filter_map(|line| line.strip_prefix("yinz "))
        .chain([
            "plugins reload clock.scm --headless",
            "plugins write clock.scm --file - --overwrite",
            "plugins start clock.scm --configuration-json {}",
        ])
    {
        let mut args = line.split_whitespace().collect::<Vec<_>>();
        args.push("--help");
        let out = run(&args);
        assert!(out.status.success(), "{line}: {out:?}");
        commands += 1;
    }
    assert_eq!(commands, 25);
}

#[test]
fn plugins_docs_guide_bundles_rust_clock() {
    let dir = tempfile::tempdir().unwrap();
    let response = success(
        command(dir.path())
            .args(["plugins", "docs", "guide"])
            .output()
            .unwrap(),
    );
    let guide = response["content"].as_str().unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("example-plugins/rust-clock");
    for (file, language) in [
        ("plugin.kdl", "kdl"),
        ("Cargo.toml", "toml"),
        ("src/main.rs", "rust"),
        ("src/unit/clock.rs", "rust"),
    ] {
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(
            guide.contains(&format!("### {file}\n\n```{language}\n{source}```")),
            "{file}"
        );
    }
    for usage in [
        "cargo build -p rust-clock",
        "yinz action launch-or-focus-plugin",
        "yinz plugins reload",
        "yinz plugins stop",
        "cargo x test -p rust-clock",
        "test(rust_clock_manifest_session)",
    ] {
        assert!(guide.contains(usage), "{usage}");
    }
    check_clock_launch(guide);
}

fn check_clock_launch(guide: &str) {
    use std::fs;
    use yinz_test_support::write_warm_script;

    let (_, clock) = guide.split_once("## Rust clock\n").unwrap();
    let (_, block) = clock.split_once("```sh\n").unwrap();
    let (script, _) = block.split_once("```").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let stage = root.join("target/clock-pane");
    fs::create_dir_all(root.join("example-plugins/rust-clock")).unwrap();
    fs::write(
        root.join("example-plugins/rust-clock/plugin.kdl"),
        "manifest",
    )
    .unwrap();
    fs::create_dir_all(root.join("target/debug")).unwrap();
    fs::copy("/usr/bin/true", root.join("target/debug/rust-clock")).unwrap();
    write_warm_script(&root.join("cargo"), r#"exit "$BUILD_STATUS""#);
    write_warm_script(&root.join("yinz"), r#"echo "$*" > launch"#);

    let run = |status: &str| {
        Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .current_dir(&root)
            .env_clear()
            .env(
                "PATH",
                std::env::join_paths([root.as_path(), Path::new("/usr/bin"), Path::new("/bin")])
                    .unwrap(),
            )
            .env("BUILD_STATUS", status)
            .output()
            .unwrap()
    };
    // Cargo can leave an executable from a previous build behind.
    let failed = run("101");
    assert_eq!(failed.status.code(), Some(101), "{failed:?}");
    assert!(!stage.exists());
    assert!(!root.join("launch").exists());

    let built = run("0");
    assert!(built.status.success(), "{built:?}");
    assert_eq!(
        fs::read_to_string(stage.join("plugin.kdl")).unwrap(),
        "manifest"
    );
    assert!(stage.join("rust-clock").is_file());
    assert_eq!(
        fs::read_to_string(root.join("launch")).unwrap(),
        format!("action launch-or-focus-plugin file:{}\n", stage.display())
    );
}

#[test]
fn plugins_docs_guide_distinguishes_manifest_and_steel() {
    let dir = tempfile::tempdir().unwrap();
    let response = success(
        command(dir.path())
            .args(["plugins", "docs", "guide"])
            .output()
            .unwrap(),
    );
    let guide = response["content"].as_str().unwrap();
    let (_, locations) = guide.split_once("## File locations and manifests").unwrap();
    let (locations, _) = locations.split_once("\n## ").unwrap();
    let locations = locations.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "`file:tools` and `file:tools/plugin.kdl`",
        "same configuration",
        "`LaunchOrFocusPlugin`",
        "edits intact",
        "running headless instance",
        "user or site plugin directory",
        "parent symlink",
        "yinz plugins list --running",
        "yinz plugins reload plugin_10",
        "600 seconds",
        "during a build is refused",
        "yinz plugins stop plugin_10",
    ] {
        assert!(locations.contains(phrase), "missing {phrase}");
    }

    let (_, panes) = guide.split_once("## Panes are declared").unwrap();
    let (panes, _) = panes.split_once("\n## ").unwrap();
    assert!(panes.contains("`pane`"));
    assert!(panes.contains(r#"pane unless="view" value="headless""#));
    assert!(panes.contains("Steel") && panes.contains("(yinz-declare-pane)"));
    assert!(panes.lines().any(|row| {
        row.starts_with("| `LaunchOrFocusPlugin`")
            && row.contains("Reuses a running headless instance")
            && row.contains("Only runners that support `pipe`")
            && row.contains("`launch_or_focus`")
    }));
    assert!(panes.lines().any(|row| {
        row.starts_with("| `yinz pipe --plugin`")
            && row.contains("Delivery requires runner support for `pipe`")
            && row.contains("directed CLI pipe reports an error")
    }));

    let (_, status) = guide.split_once("## Read runtime status").unwrap();
    let status = status.split_whitespace().collect::<Vec<_>>().join(" ");
    for phrase in [
        "save A's absolute manifest path",
        "B's `location` and a cleared `latest_error`",
        "The ID now selects B's log",
        "yinz plugins log /absolute/path/to/A/plugin.kdl",
    ] {
        assert!(status.contains(phrase), "missing {phrase}");
    }

    let (_, permissions) = guide.split_once("## Answer a permission request").unwrap();
    let (manifest, steel) = permissions.split_once("### Steel plugins").unwrap();
    assert!(manifest.contains("without a dialog"));
    assert!(manifest.contains(r#"permissions "ReadApplicationState""#));
    assert!(manifest.contains("yinz plugins reload file:tools"));
    assert!(steel.contains("host-owned modal"));
}

#[test]
fn plugins_docs_protocol_matches_committed_document() {
    let dir = tempfile::tempdir().unwrap();
    let output = command(dir.path())
        .args(["plugins", "docs", "protocol"])
        .output()
        .unwrap();
    let content = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/PLUGIN_PROTOCOL.md"),
    )
    .unwrap();
    assert!(content.ends_with('\n'));
    let response = success(output);
    assert_eq!(response, json!({"section":"protocol","content":content}));

    // A plugin author without the schema can still handle a missing target
    // and correlate a picker completion with the original request.
    let bundled = response["content"].as_str().unwrap();
    for detail in [
        "GetPaneInfo: PaneInfo | null;",
        "interface PaneInfo {",
        "GetTabInfo: TabInfo | null;",
        "interface TabInfo {",
        "PickResult: { request_id: string; result: { Ok: string | null } | { Err: string } };",
    ] {
        assert!(
            bundled.contains(detail),
            "missing from bundled docs: {detail}"
        );
    }
}

fn failure(out: Output, expected: &str) {
    assert!(!out.status.success());
    assert!(
        out.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains(expected),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn underline_metrics_setup_validation_points_to_a_copyable_example() {
    use yinz_config::config::Config;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("invalid.kdl");
    for key in ["underline_offset", "underline_thickness"] {
        let setting = format!("{key} -1.5");
        std::fs::write(&path, format!("terminal {{ {setting}; }}")).unwrap();
        let output = command(dir.path())
            .arg("--config")
            .arg(&path)
            .args(["setup", "--check"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        for expected in [
            path.to_str().unwrap(),
            key,
            setting.as_str(),
            "between -64 and 64",
            "yinz setup --dump-config",
        ] {
            assert!(stderr.contains(expected), "{stderr}");
        }
    }

    let output = command(dir.path())
        .args(["setup", "--dump-config"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let dump = String::from_utf8(output.stdout).unwrap();
    let defaults = Config::from_kdl(&dump, None).unwrap();
    assert_eq!(defaults.terminal.underline_offset, None);
    assert_eq!(defaults.terminal.underline_thickness, None);

    let example = dump
        .lines()
        .skip_while(|line| *line != "// terminal {")
        .map_while(|line| line.strip_prefix("// "))
        .collect::<Vec<_>>()
        .join("\n");
    let example = Config::from_kdl(&example, None).unwrap();
    assert_eq!(example.terminal.underline_offset, Some(-2));
    assert_eq!(example.terminal.underline_thickness, Some(1));
    assert_eq!(example.terminal.minimum_contrast, Some(1.0));
    assert_eq!(example.terminal.opacity, Some(1.0));
    assert_eq!(
        example.terminal.opacity_mode,
        Some(yinz_types::input::native_terminal::OpacityMode::Background)
    );
}

#[cfg(unix)]
#[test]
fn underline_metrics_reconfigure_reaches_session_lookup_with_a_fifo_main() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let regular = dir.path().join("regular.kdl");
    std::fs::write(&regular, "terminal { underline_offset -2; }").unwrap();
    let fifo = dir.path().join("fifo.kdl");
    let fifo_name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { nix::libc::mkfifo(fifo_name.as_ptr(), 0o600) }, 0);
    let regular_link = dir.path().join("regular-link.kdl");
    let fifo_link = dir.path().join("fifo-link.kdl");
    symlink(&regular, &regular_link).unwrap();
    symlink(&fifo, &fifo_link).unwrap();

    let session = "absent-underline-session";
    for main in [&regular, &regular_link, &fifo, &fifo_link] {
        let mut child = command(dir.path())
            .env("YINZ_TEST_CACHE_DIR", dir.path().join("cache"))
            .arg("--config-dir")
            .arg(dir.path())
            .arg("--config")
            .arg(main)
            .args([
                "--session",
                session,
                "action",
                "reconfigure",
                "--kdl",
                "terminal { underline_offset 0; }",
            ])
            .spawn()
            .unwrap();
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                },
                status => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("reconfigure did not reach session lookup with {main:?}: {status:?}");
                },
            }
        }
        failure(
            child.wait_with_output().unwrap(),
            &format!("Session '{session}' not found."),
        );
    }
}

struct Session(tempfile::TempDir, String, Option<AttachedClient>);
const ATTACH_OUTPUT_LIMIT: usize = 32 * 1024;

fn capture_tail(mut reader: impl Read, output: &Watched<Vec<u8>>) {
    let mut buffer = [0; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let mut output = output.lock();
                let excess = (output.len() + count).saturating_sub(ATTACH_OUTPUT_LIMIT);
                output.drain(..excess);
                output.extend_from_slice(&buffer[..count]);
            },
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn attachment_logs(root: &Path, output: &mut Vec<u8>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            attachment_logs(&path, output);
        } else if path.file_name().is_some_and(|name| name == "yinz.log") {
            use std::io::{Seek, SeekFrom};
            if let Ok(mut file) = std::fs::File::open(&path) {
                let _ = file.seek(SeekFrom::End(-(ATTACH_OUTPUT_LIMIT as i64)));
                let tail = Watched::new(std::mem::take(output));
                capture_tail(file, &tail);
                *output = std::mem::take(&mut *tail.lock());
            }
        }
    }
}

struct AttachedClient(
    std::process::Child,
    Option<std::thread::JoinHandle<()>>,
    Watched<Vec<u8>>,
);
impl AttachedClient {
    fn new(dir: &Path) -> Self {
        Self::with_options(dir, &[])
    }

    fn with_options(dir: &Path, options: &[&str]) -> Self {
        Self::attach(dir, options, 160, capture_tail).0
    }

    fn attach(
        dir: &Path,
        options: &[&str],
        columns: u16,
        capture: fn(std::fs::File, &Watched<Vec<u8>>),
    ) -> (Self, std::fs::File) {
        let pty = nix::pty::openpty(
            Some(&nix::pty::Winsize {
                ws_row: 60,
                ws_col: columns,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .unwrap();
        let slave = std::fs::File::from(pty.slave);
        let child = command(dir)
            .args([
                "--config-dir",
                dir.to_str().unwrap(),
                "attach",
                "portable-test",
            ])
            .args(options)
            .env("TERM", "xterm-256color")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave)
            .spawn()
            .unwrap();
        let output = Watched::default();
        let captured = output.clone();
        let input = std::fs::File::from(pty.master);
        let reader_file = input.try_clone().unwrap();
        let reader = std::thread::spawn(move || capture(reader_file, &captured));
        (Self(child, Some(reader), output), input)
    }
}
impl Drop for AttachedClient {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        if let Some(reader) = self.1.take() {
            reader.join().unwrap();
        }
    }
}
impl Session {
    fn new() -> Self {
        Self::start(|_| {}, false)
    }
    fn with_setup(setup: impl FnOnce(&Path)) -> Self {
        Self::start(setup, true)
    }
    fn start(setup: impl FnOnce(&Path), attach: bool) -> Self {
        Self::start_with_command(|dir, _| setup(dir), attach)
    }
    fn start_with_command(setup: impl FnOnce(&Path, &mut Command), attach: bool) -> Self {
        let mut session = Self(tempfile::tempdir().unwrap(), String::new(), None);
        let dir = session.0.path();
        yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), &dir.join("yinz")).unwrap();
        assert!(Command::new("git")
            .arg("init")
            .arg("--quiet")
            .arg(dir)
            .status()
            .unwrap()
            .success());
        std::fs::write(dir.join("config.kdl"), "plugins { project-store location=\"yinz:project-store\" { shared true; }; agent-service location=\"yinz:agent-service\" { shared true; }; }\nload_plugins clear-defaults=true { \"project-store\"; \"agent-service\"; }\ndetachable_panes false\n").unwrap();
        std::fs::write(dir.join("layout.kdl"), "layout { pane command=\"/bin/sh\" { args \"-c\" \"printf 'PORTABLE READY\\n'; exec /bin/sh\"; }; }\n").unwrap();
        let mut start = command(dir);
        setup(dir, &mut start);
        let out = start
            .args([
                "--config-dir",
                dir.to_str().unwrap(),
                "--config",
                "config.kdl",
                "--layout",
                "layout.kdl",
                "attach",
                "--create-background",
                "portable-test",
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let pane = session.run(
            &[
                "action",
                "new-pane",
                "--",
                "/bin/sh",
                "-c",
                "printf 'PORTABLE READY\n'; exec /bin/sh",
            ],
            None,
        );
        assert!(
            pane.status.success(),
            "{}",
            String::from_utf8_lossy(&pane.stderr)
        );
        session.1 = String::from_utf8(pane.stdout).unwrap().trim().to_owned();
        success(session.run(
            &[
                "action",
                "pane-wait",
                &session.1,
                "--contains",
                "PORTABLE READY",
            ],
            None,
        ));
        // Wait for the background session to serve pane actions before probing attachment.
        if attach {
            session.2 = Some(AttachedClient::new(session.0.path()));
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                let response = session.run(&["action", "list-clients"], None);
                let client = session.2.as_mut().unwrap();
                let status = client.0.try_wait().unwrap();
                let response_text = std::str::from_utf8(&response.stdout);
                let attached = response_text.is_ok_and(|text| text.trim().lines().count() >= 2);
                if status.is_some()
                    || !response.status.success()
                    || !response.stderr.is_empty()
                    || response_text.is_err()
                    || (!attached && std::time::Instant::now() >= deadline)
                {
                    let _ = client.0.kill();
                    let final_status = client.0.wait().unwrap();
                    client.1.take().unwrap().join().unwrap();
                    let mut logs = Vec::new();
                    attachment_logs(session.0.path(), &mut logs);
                    panic!(
                        "terminal client failed to attach: {final_status}; observed exit: {status:?}\nterminal output:\n{}\nlist-clients: {}\nstdout: {}\nstderr: {}\nserver logs:\n{}",
                        String::from_utf8_lossy(&client.2.lock()),
                        response.status,
                        String::from_utf8_lossy(&response.stdout),
                        String::from_utf8_lossy(&response.stderr),
                        String::from_utf8_lossy(&logs),
                    );
                }
                if attached {
                    break;
                }
            }
        }
        session
    }
    fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = command(self.0.path());
        cmd.args([
            "--config-dir",
            self.0.path().to_str().unwrap(),
            "--session",
            "portable-test",
        ])
        .args(args);
        cmd
    }
    fn run(&self, args: &[&str], input: Option<&str>) -> Output {
        eprintln!("CLI {args:?}");
        let mut cmd = self.cmd(args);
        if let Some(input) = input {
            let mut child = cmd.stdin(Stdio::piped()).spawn().unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            child.wait_with_output().unwrap()
        } else {
            cmd.output().unwrap()
        }
    }
    fn fetch(&self, request: FetchRequest) -> DataRows {
        serde_json::from_value(success(self.run(
            &["data", "fetch", "--namespace", "shared:yinz", "--file", "-"],
            Some(&serde_json::to_string(&request).unwrap()),
        )))
        .unwrap()
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = command(self.0.path())
            .args(["kill-session", "portable-test"])
            .output();
        self.2.take();
        if std::thread::panicking() {
            let mut logs = Vec::new();
            attachment_logs(self.0.path(), &mut logs);
            eprintln!("server logs:\n{}", String::from_utf8_lossy(&logs));
        }
    }
}

#[test]
fn reconfigure_runner_stdin_diagnostic() {
    let session = Session::new();
    let runners = r#"plugin_runners {
    python "python3" "-m" "yinz_runner" {
        env {
            MODE "plain"
        }
    }
    tools "/opt/tools/runner" "--quiet"
}
"#;
    for (entry, diagnostic) in [
        (
            "MODE 1",
            "expected a positional string without NUL (at 4:18)",
        ),
        (
            r#"MODE "plain"; MODE "two""#,
            "plugin_runners: duplicate environment key (at 4:27)",
        ),
    ] {
        let fragment = runners.replace(r#"MODE "plain""#, entry);
        for args in [
            &["action", "reconfigure"][..],
            &["action", "reconfigure", "--write"],
        ] {
            let out = session.run(args, Some(&fragment));
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{stderr}");
            assert!(
                stderr
                    .trim_end()
                    .ends_with(&format!("the config fragment does not parse: {diagnostic}")),
                "{stderr}"
            );
        }
    }
}

#[test]
fn close_pane_by_ref_targets_only_the_named_supervisor() {
    let session = Session::start(
        |dir| {
            let config = dir.join("config.kdl");
            std::fs::write(
                &config,
                std::fs::read_to_string(&config)
                    .unwrap()
                    .replace("detachable_panes false", "detachable_panes true"),
            )
            .unwrap();
        },
        false,
    );
    let before = success(
        command(session.0.path())
            .args(["pty-host", "list", "--json"])
            .output()
            .unwrap(),
    );
    let panes = before.as_array().unwrap();
    assert_eq!(panes.len(), 2, "{before}");
    let target = panes[0]["host_id"].as_str().unwrap();
    let caller = panes[1]["host_id"].as_str().unwrap();
    let args = ["action", "close-pane", "--pane-ref", target];
    let closed = command(session.0.path())
        .env("YINZ_PANE_REF", caller)
        .args(args)
        .output()
        .unwrap();
    assert!(closed.status.success(), "{closed:?}");
    // Sending the same ref directly to the server after closure must fail,
    // even with another pane in the session available for focus.
    failure(session.run(&args, None), target);
    let context = success(
        command(session.0.path())
            .env("YINZ_PANE_REF", caller)
            .args(["action", "context"])
            .output()
            .unwrap(),
    );
    assert!(context["pane"].is_object(), "{context}");
}

#[test]
fn repl_connects_automatically_and_preserves_input_and_output_behavior() {
    let session = Session::with_setup(|dir| {
        let config = dir.join("config.kdl");
        let source = std::fs::read_to_string(&config).unwrap();
        std::fs::write(
            config,
            source.replace("detachable_panes false", "detachable_panes true"),
        )
        .unwrap();
    });
    let expression = r#"(define id (hash-ref (yinz-command "GetPluginIds") "plugin_id")) (if (number? id) (+ 20 22) (error "missing plugin ID"))"#;
    let output = command(session.0.path())
        .args(["repl", "--eval", expression])
        .output()
        .unwrap();
    assert_eq!(success(output), json!(42));
    assert_eq!(
        success(session.run(&["repl"], Some("(define answer 6)\n(* answer 7)\n"))),
        json!(42)
    );
    for input in [None, Some("(display \"before\") (error \"failed\")")] {
        let args = if input.is_some() {
            vec!["repl"]
        } else {
            vec!["repl", "--eval", "(display \"before\") (error \"failed\")"]
        };
        let output = session.run(&args, input);
        assert!(!output.status.success());
        assert_eq!(output.stdout, b"before");
        assert!(String::from_utf8_lossy(&output.stderr).contains("failed"));
    }

    // A real pane supplies session metadata and a terminal for interactive input.
    let output = session.run(
        &[
            "action",
            "new-pane",
            "--",
            env!("CARGO_BIN_EXE_yinz"),
            "repl",
        ],
        None,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let pane = String::from_utf8(output.stdout).unwrap();
    let pane = pane.trim();
    success(session.run(
        &[
            "action",
            "pane-wait",
            pane,
            "--contains",
            "Connected to Yinz session portable-test.",
        ],
        None,
    ));
    let terminal = pane.strip_prefix("terminal_").unwrap();
    let output = session.run(
        &[
            "action",
            "write-chars",
            "--pane-id",
            terminal,
            "(define answer\n  42)\nmissing-name\n",
        ],
        None,
    );
    assert!(output.status.success());
    // The error prefix can scroll out of a short pane before the full diagnostic arrives.
    let error_wait = session.run(
        &[
            "action",
            "pane-wait",
            pane,
            "--contains",
            "Cannot reference an identifier",
        ],
        None,
    );
    if !error_wait.status.success() {
        let dump = session.run(&["action", "dump-screen", "--pane-id", pane], None);
        eprintln!(
            "REPL viewport at timeout: {}",
            String::from_utf8_lossy(&dump.stdout)
        );
    }
    success(error_wait);
    assert!(session
        .run(
            &[
                "action",
                "write-chars",
                "--pane-id",
                terminal,
                "(display \"answer=\") (+ answer 1)\n"
            ],
            None,
        )
        .status
        .success());
    success(session.run(
        &["action", "pane-wait", pane, "--contains", "answer=43"],
        None,
    ));
    assert!(session
        .run(
            &["action", "write-chars", "--pane-id", terminal, ":quit\n"],
            None,
        )
        .status
        .success());
}

#[test]
fn background_operations_data_revisions_and_waits_work_without_chat() {
    let session = Session::new();
    let pane = session.1.as_str();
    let id = pane.strip_prefix("terminal_").unwrap();
    let context = success(session.run(&["action", "context"], None));
    assert!(
        context["pane"].is_null(),
        "outside-pane discovery must not guess"
    );
    assert!(context["missing"]
        .as_array()
        .unwrap()
        .contains(&json!("caller_pane")));
    success(session.run(
        &[
            "action",
            "project-remember",
            "work",
            "--root",
            session.0.path().to_str().unwrap(),
        ],
        None,
    ));
    success(session.run(&["action", "project-assign", "work", "--tab-id", "0"], None));
    assert_eq!(
        success(session.run(&["action", "context", "--pane-id", id], None))["project"],
        "work"
    );
    success(session.run(&["agent", "register", id, "reviewer"], None));
    success(session.run(
        &[
            "action",
            "project-remember",
            "other",
            "--root",
            "/work/other",
        ],
        None,
    ));
    success(session.run(
        &["action", "project-assign", "other", "--tab-id", "0"],
        None,
    ));
    let assigned = success(session.run(&["agent", "list", "--project", "other", "--json"], None));
    assert!(
        assigned["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| agent["pane_id"] == pane),
        "explicit tab assignment must outrank cwd discovery"
    );
    success(session.run(&["action", "project-assign", "work", "--tab-id", "0"], None));
    success(session.run(&["action", "project-forget", "other"], None));
    assert!(!session
        .run(
            &[
                "agent",
                "wait",
                pane,
                "--until",
                "idle",
                "--timeout",
                "1ms",
                "--json"
            ],
            None
        )
        .status
        .success());
    let waiter = session
        .cmd(&["action", "pane-wait", pane, "--contains", "CLI_CHANGED"])
        .spawn()
        .unwrap();
    assert!(session
        .run(
            &[
                "action",
                "write-chars",
                "--pane-id",
                pane,
                "printf CLI_CHANGED\n"
            ],
            None
        )
        .status
        .success());
    let waited = waiter.wait_with_output().unwrap();
    if !waited.status.success() {
        eprintln!(
            "pane dump: {}",
            String::from_utf8_lossy(
                &session
                    .run(&["action", "dump-screen", "--pane-id", pane], None)
                    .stdout
            )
        );
    }
    success(waited);
    failure(
        session.run(
            &[
                "action",
                "pane-wait",
                pane,
                "--contains",
                "never produced marker",
                "--timeout",
                "1",
            ],
            None,
        ),
        "deadline",
    );
    failure(
        session.run(
            &["action", "pane-wait", "terminal_99999", "--contains", "x"],
            None,
        ),
        "not found",
    );
    success(session.run(&["action", "pane-wait", "terminal_99999", "--closed"], None));

    let rows = session.fetch(FetchRequest::entity("project").select(["id", "rev", "name", "root"]));
    let row = &rows.rows[0];
    let row_id = integer(rows.get(row, "id"));
    let rev = integer(rows.get(row, "rev"));
    let guarded = |revision| json!({"Update":{"entity":"project","filter":{"Eq":["id",{"Int":row_id}]},"values":[["worktree_dir",{"Text":"trees"}]],"expect_rev":revision}});
    let apply = |mutations: Value| {
        session.run(
            &["data", "apply", "--namespace", "shared:yinz", "--file", "-"],
            Some(&mutations.to_string()),
        )
    };
    success(apply(json!([guarded(rev)])));
    failure(apply(json!([guarded(rev)])), "revision");
    let fresh =
        session.fetch(FetchRequest::entity("project").select(["id", "rev", "worktree_dir"]));
    let now = integer(fresh.get(&fresh.rows[0], "rev"));
    failure(apply(json!([guarded(now), guarded(999999)])), "revision");
    assert_eq!(
        session.fetch(FetchRequest::entity("project").select(["id", "rev", "worktree_dir"])),
        fresh,
        "failed batch rolls back the first update too"
    );
    let deletion = Mutation::Delete {
        entity: "project".into(),
        filter: Pred::eq("id", row_id),
    };
    failure(apply(json!([deletion])), "AssertRows");
    let config = success(session.run(&["action", "project-config-read", "work"], None));
    assert!(config["source"].is_null());
    assert_eq!(config["config"]["sections"], json!({}));
    let source = "agent_exit { default_branch \"main\"; }\nmerge_queue { ci_command \"cargo x ci check\"; }\n";
    let written = success(session.run(
        &["action", "project-config-write", "work", "--file", "-"],
        Some(&json!({"source": source, "expected": null}).to_string()),
    ));
    let config = success(session.run(&["action", "project-config-read", "work"], None));
    assert_eq!(config, written);
    assert_eq!(config["source"], source);
    assert_eq!(
        config["config"]["sections"]["merge_queue"]["children"][0]["arguments"],
        json!(["cargo x ci check"])
    );
    failure(
        session.run(
            &["action", "project-config-write", "work", "--file", "-"],
            Some("{\"source\":\"\",\"expected\":null}"),
        ),
        "changed",
    );
    success(session.run(&["action", "project-rename", "work", "renamed"], None));
    assert_eq!(
        success(session.run(&["action", "context", "--pane-id", id], None))["project"],
        "renamed"
    );
    let listed = success(session.run(&["action", "project-list"], None));
    let renamed = listed["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|project| project["name"] == "renamed")
        .expect("renamed project is listed");
    assert_eq!(
        Path::new(renamed["root"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        session.0.path().canonicalize().unwrap()
    );
    assert!(!listed["live"].is_null());
    let catalog = success(session.run(&["data", "catalog"], None));
    assert!(catalog
        .as_array()
        .unwrap()
        .iter()
        .any(|entity| entity["namespace"] == "shared:yinz"));
    let runs = success(session.run(&["agent", "runs", "--project", "renamed"], None));
    assert!(runs["runs"].is_array());
    failure(
        session.run(&["agent", "run", "missing-run"], None),
        "no such run",
    );
    let panes = success(session.run(&["action", "list-panes", "--json"], None));
    assert!(!panes
        .as_array()
        .unwrap()
        .iter()
        .any(|pane| pane["plugin_url"] == "agents"));

    assert!(Command::new("git")
        .current_dir(session.0.path())
        .args([
            "-c",
            "user.name=CLI Test",
            "-c",
            "user.email=cli@example.invalid",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "fixture"
        ])
        .status()
        .unwrap()
        .success());
    let executable = session.0.path().join("codex");
    yinz_test_support::write_warm_script(
        &executable,
        "#!/bin/sh\nprintf AGENT_READY\nexec /bin/sh\n",
    );
    let spawned = success(
        session.run(
            &["agent", "spawn", "--file", "-", "--json"],
            Some(
                &json!({
                    "command":executable, "hooks":false,
                    "project":"renamed", "branch":"review", "base":"HEAD"
                })
                .to_string(),
            ),
        ),
    );
    let spawned = &spawned["spawned"];
    let spawned_pane = spawned["pane_id"].as_str().unwrap().to_owned();
    assert_eq!(spawned["branch"], "review");
    assert!(Path::new(spawned["cwd"].as_str().unwrap())
        .join(".git")
        .is_file());
    success(session.run(
        &[
            "action",
            "pane-wait",
            &spawned_pane,
            "--contains",
            "AGENT_READY",
        ],
        None,
    ));
    let spawned_id = spawned_pane.strip_prefix("terminal_").unwrap();
    success(session.run(&["agent", "register", spawned_id, "reviewer"], None));
    success(session.run(&["agent", "read", &spawned_pane, "--json"], None));
    // Reload the metadata owner with no chat loaded, then query its persisted assignment.
    assert!(session
        .run(
            &["action", "start-or-reload-plugin", "yinz:agent-service"],
            None
        )
        .status
        .success());
    assert_eq!(
        success(session.run(&["action", "context", "--pane-id", id], None))["project"],
        "renamed"
    );
    assert!(session
        .run(&["action", "close-pane", "--pane-id", &spawned_pane], None)
        .status
        .success());
    success(session.run(&["action", "pane-wait", &spawned_pane, "--closed"], None));
}

#[test]
fn checked_plugin_edits_and_installed_tests_work_without_chat() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("yinz")).unwrap();
    let plugin_command = || {
        let mut cmd = command(dir.path());
        cmd.arg("--config-dir").arg(dir.path().join("yinz"));
        cmd
    };
    let source = dir.path().join("source.scm");
    std::fs::write(
        &source,
        r#"(yinz-declare-pane) (define (render rows columns) "FIRST")"#,
    )
    .unwrap();
    let out = plugin_command()
        .args(["plugins", "write", "fixture.scm", "--file"])
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let installed = std::path::PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
    let edits = dir.path().join("edits.json");
    let edit = || {
        plugin_command()
            .args(["plugins", "edit", "fixture.scm", "--file"])
            .arg(&edits)
            .output()
            .unwrap()
    };
    std::fs::write(&edits, r#"[{"old_string":"FIRST","new_string":"SECOND"}]"#).unwrap();
    success(edit());
    let saved = std::fs::read_to_string(&installed).unwrap();
    assert!(saved.contains("SECOND"));
    assert!(installed.with_file_name("fixture.bak.scm").is_file());
    std::fs::write(&edits, r#"[{"old_string":"SECOND","new_string":"THIRD"},{"old_string":"MISSING","new_string":"bad"}]"#).unwrap();
    assert!(!edit().status.success());
    assert_eq!(std::fs::read_to_string(&installed).unwrap(), saved);
    std::fs::write(installed.with_file_name("fixture.test.scm"), r#"(test "renders edited source" (lambda () (test-load-plugin "./fixture.scm") (assert-equal (test-render) "SECOND")))"#).unwrap();
    let report = success(
        plugin_command()
            .args(["plugins", "test", "fixture.scm", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(report["tests"][0]["status"], "passed");
}

fn output_text(out: Output) -> String {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

struct GitPlugins {
    directory: tempfile::TempDir,
    server: Option<std::process::Child>,
}
impl GitPlugins {
    fn new() -> Self {
        let fixture = Self {
            directory: tempfile::tempdir().unwrap(),
            server: None,
        };
        fixture.git(&["init", "--quiet", "-b", "main"]);
        std::fs::create_dir(fixture.directory.path().join("nested")).unwrap();
        fixture.write("v1");
        fixture.commit();
        fixture.git(&["tag", "v1"]);
        fixture.git(&["branch", "feature"]);
        fixture
    }
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(self.directory.path())
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "user.name=Plugin test",
                "-c",
                "user.email=plugin@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    fn write(&self, version: &str) {
        std::fs::write(self.directory.path().join("main.scm"), format!(r#"
(yinz-declare-pane)
(define greeting "")
(define (load config) (when (hash-contains? config "greeting") (set! greeting (hash-ref config "greeting"))))
(define (render rows columns) (string-append "hello {version} " greeting))
"#)).unwrap();
        std::fs::write(
            self.directory.path().join("shared.scm"),
            format!(r#"(provide version) (define version "{version}")"#),
        )
        .unwrap();
        std::fs::write(self.directory.path().join("nested/main.scm"), r#"
(require "../shared.scm")
(yinz-declare-pane)
(define greeting "")
(define (load config) (when (hash-contains? config "greeting") (set! greeting (hash-ref config "greeting"))))
(define (render rows columns) (string-append "nested " version " " greeting))
"#).unwrap();
    }
    fn commit(&self) -> String {
        self.git(&["add", "."]);
        self.git(&["commit", "--quiet", "-m", "fixture version"]);
        self.git(&["rev-parse", "HEAD"])
    }
    fn serve(&mut self) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        self.server = Some(
            Command::new("git")
                .process_group(0)
                .args([
                    "daemon",
                    "--listen=127.0.0.1",
                    &format!("--port={port}"),
                    "--export-all",
                    "--reuseaddr",
                    &format!("--base-path={}", self.directory.path().display()),
                    self.directory.path().to_str().unwrap(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                std::time::Instant::now() < deadline,
                "Git daemon did not start"
            );
            std::thread::yield_now();
        }
        format!("git://127.0.0.1:{port}/")
    }
    fn stop(&mut self) {
        if let Some(mut server) = self.server.take() {
            // Git spawns git-daemon, which can spawn connection workers.
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(server.id() as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
            let _ = server.wait();
        }
    }
}
impl Drop for GitPlugins {
    fn drop(&mut self) {
        self.stop();
    }
}

fn plugin_config(dir: &Path, repo: &str, pins: Option<&str>, layout: bool) {
    std::fs::write(dir.join("config.kdl"), format!("load_plugins clear-defaults=true {{}}\ndetachable_panes false\nshow_release_notes false\nplugins {{ hello repo=\"{repo}\" {{ greeting \"CONFIGURED\"; }}; }}\n")).unwrap();
    std::fs::create_dir(dir.join("config.d")).unwrap();
    let mut aliases = format!("plugins {{ nested repo=\"{repo}\" entrypoint=\"nested/main.scm\" {{ greeting \"NESTED_CONFIG\"; }}; ");
    if let Some(commit) = pins {
        aliases.push_str(&format!("branch repo=\"{repo}\" branch=\"feature\" {{ greeting \"BRANCH_CONFIG\"; }}; tagged repo=\"{repo}\" tag=\"v1\" {{ greeting \"TAG_CONFIG\"; }}; pinned repo=\"{repo}\" commit=\"{commit}\" {{ greeting \"COMMIT_CONFIG\"; }}; "));
    }
    aliases.push_str("}\n");
    std::fs::write(dir.join("config.d/plugins.kdl"), aliases).unwrap();
    if layout {
        std::fs::write(
            dir.join("layout.kdl"),
            "layout { pane { plugin location=\"hello\"; }; pane command=\"/bin/sh\"; }\n",
        )
        .unwrap();
    }
}

impl Session {
    fn plugin_cli(&self, args: &[&str]) -> String {
        output_text(self.run(args, None))
    }
    fn plugin_pane(&self, alias: &str) -> String {
        let panes = success(self.run(&["action", "list-panes", "--json"], None));
        let matches = panes
            .as_array()
            .unwrap()
            .iter()
            .filter(|pane| pane["plugin_url"] == alias)
            .collect::<Vec<_>>();
        assert_eq!(matches.len(), 1, "{panes}");
        format!("plugin_{}", matches[0]["id"].as_u64().unwrap())
    }
    fn rendered(&self, pane: &str, content: &str) {
        success(self.run(&["action", "pane-wait", pane, "--contains", content], None));
    }
    fn load_plugin(&self, alias: &str) -> String {
        self.plugin_cli(&["action", "launch-or-focus-plugin", alias])
    }
    fn reload_plugin(&self, alias: &str, pane: &str, content: &str) {
        self.plugin_cli(&["plugins", "reload", alias]);
        self.rendered(pane, content);
        assert_eq!(self.plugin_pane(alias), pane);
    }
}

#[test]
fn local_git_plugin_cli_reload_preserves_dirty_sources_and_configuration() {
    let fixture = GitPlugins::new();
    let session = Session::with_setup(|dir| {
        let repo = fixture.directory.path().to_str().unwrap();
        plugin_config(dir, repo, None, true);
        std::fs::write(
            dir.join("config.d/status.kdl"),
            format!("plugins {{ strider repo={repo:?}; plugin_42 repo={repo:?}; }}\n"),
        )
        .unwrap();
    });
    let hello = session.plugin_pane("hello");
    session.rendered(&hello, "hello v1 CONFIGURED");
    let nested = session.load_plugin("nested");
    session.rendered(&nested, "nested v1 NESTED_CONFIG");
    let repositories = session.plugin_cli(&["plugins", "status"]);
    for name in ["hello", "nested", "strider", "plugin_42"] {
        assert!(
            repositories
                .lines()
                .any(|row| row.starts_with(&format!("{name}:"))),
            "{repositories}"
        );
    }
    let mixed = session.plugin_cli(&[
        "plugins",
        "status",
        "strider",
        "yinz:strider",
        "plugin_42",
        &hello,
    ]);
    let rows: Vec<_> = mixed.lines().collect();
    assert_eq!(rows.len(), 4, "{mixed}");
    assert!(
        rows[0].starts_with("strider:") && rows[0].contains("user-managed"),
        "{mixed}"
    );
    assert!(
        rows[1].starts_with("yinz:strider declared runner: steel"),
        "{mixed}"
    );
    assert!(
        rows[2].starts_with("plugin_42:") && rows[2].contains("user-managed"),
        "{mixed}"
    );
    assert!(rows[3].starts_with(&hello), "{mixed}");
    for alias in ["hello", "nested"] {
        assert!(session
            .plugin_cli(&["plugins", "install", alias])
            .contains("user-managed"));
        assert!(session
            .plugin_cli(&["plugins", "status", alias])
            .contains("user-managed"));
        assert!(
            success(session.run(&["plugins", "check", alias, "--json"], None))["diagnostics"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
    failure(
        session.run(&["plugins", "install", "unknown"], None),
        "not a configured repository plugin",
    );
    fixture.write("v2");
    let head = fixture.git(&["rev-parse", "HEAD"]);
    let status = fixture.git(&["status", "--porcelain=v1"]);
    let diff = fixture.git(&["diff", "HEAD"]);
    let index = std::fs::read(fixture.directory.path().join(".git/index")).unwrap();
    session.plugin_cli(&["plugins", "update"]);
    session.rendered(&hello, "hello v1 CONFIGURED");
    session.rendered(&nested, "nested v1 NESTED_CONFIG");
    session.reload_plugin("hello", &hello, "hello v2 CONFIGURED");
    session.reload_plugin("nested", &nested, "nested v2 NESTED_CONFIG");
    assert_eq!(fixture.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(fixture.git(&["status", "--porcelain=v1"]), status);
    assert_eq!(fixture.git(&["diff", "HEAD"]), diff);
    assert_eq!(
        std::fs::read(fixture.directory.path().join(".git/index")).unwrap(),
        index
    );
    assert!(!session.0.path().join("yinz/plugin-repositories").exists());

    std::fs::write(session.0.path().join("config.d/plugins.kdl"), format!("plugins {{ nested repo=\"{}\" entrypoint=\"main.scm\" {{ greeting \"REFRESHED\"; }}; }}\n", fixture.directory.path().display())).unwrap();
    assert!(session
        .plugin_cli(&["plugins", "status", "nested"])
        .contains("entrypoint=main.scm"));
    // The config watcher is asynchronous; retry future launches until its new
    // declaration renders, waiting on content rather than a fixed delay.
    session.plugin_cli(&["action", "close-pane", "--pane-id", &nested]);
    success(session.run(&["action", "pane-wait", &nested, "--closed"], None));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let refreshed = session.load_plugin("nested");
        let out = session.run(
            &[
                "action",
                "pane-wait",
                &refreshed,
                "--contains",
                "hello v2 REFRESHED",
                "--timeout",
                "1",
            ],
            None,
        );
        if out.status.success() {
            success(out);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "config drop-in did not reach future launches"
        );
        session.plugin_cli(&["action", "close-pane", "--pane-id", &refreshed]);
        success(session.run(&["action", "pane-wait", &refreshed, "--closed"], None));
    }
}

#[test]
fn remote_git_plugin_cli_install_update_reload_pins_and_offline() {
    let mut fixture = GitPlugins::new();
    let v1 = fixture.git(&["rev-parse", "HEAD"]);
    let remote = fixture.serve();
    let session = Session::with_setup(|dir| plugin_config(dir, &remote, Some(&v1), false));
    assert!(session
        .plugin_cli(&["plugins", "status", "hello"])
        .contains("not installed"));
    failure(
        session.run(&["plugins", "install", "unknown"], None),
        "not a configured repository plugin",
    );
    assert!(session.plugin_cli(&["plugins", "install"]).contains(&v1));
    for alias in ["hello", "nested", "branch", "tagged", "pinned"] {
        assert!(session
            .plugin_cli(&["plugins", "status", alias])
            .contains(&v1));
        success(session.run(&["plugins", "check", alias, "--json"], None));
    }
    let hello = session.load_plugin("hello");
    let nested = session.load_plugin("nested");
    let branch = session.load_plugin("branch");
    session.rendered(&hello, "hello v1 CONFIGURED");
    session.rendered(&nested, "nested v1 NESTED_CONFIG");
    session.rendered(&branch, "hello v1 BRANCH_CONFIG");
    // A separate server and data directory exercise installation triggered by a layout.
    let first_load = Session::with_setup(|dir| plugin_config(dir, &remote, None, true));
    let first_pane = first_load.plugin_pane("hello");
    first_load.rendered(&first_pane, "hello v1 CONFIGURED");
    assert!(first_load
        .plugin_cli(&["plugins", "status", "hello"])
        .contains(&v1));
    drop(first_load);

    fixture.write("v2");
    let v2 = fixture.commit();
    fixture.git(&["branch", "-f", "feature", &v2]);
    session.plugin_cli(&["plugins", "install"]);
    for alias in ["hello", "nested", "branch", "tagged", "pinned"] {
        assert!(session
            .plugin_cli(&["plugins", "status", alias])
            .contains(&v1));
    }
    session.plugin_cli(&["plugins", "update"]);
    for alias in ["hello", "nested", "branch"] {
        assert!(session
            .plugin_cli(&["plugins", "status", alias])
            .contains(&v2));
    }
    session.rendered(&hello, "hello v1 CONFIGURED");
    session.rendered(&nested, "nested v1 NESTED_CONFIG");
    session.rendered(&branch, "hello v1 BRANCH_CONFIG");
    session.reload_plugin("hello", &hello, "hello v2 CONFIGURED");
    session.reload_plugin("nested", &nested, "nested v2 NESTED_CONFIG");
    session.reload_plugin("branch", &branch, "hello v2 BRANCH_CONFIG");
    for (alias, greeting) in [("tagged", "TAG_CONFIG"), ("pinned", "COMMIT_CONFIG")] {
        assert!(session
            .plugin_cli(&["plugins", "status", alias])
            .contains(&v1));
        let pane = session.load_plugin(alias);
        session.reload_plugin(alias, &pane, &format!("hello v1 {greeting}"));
    }

    std::fs::remove_file(fixture.directory.path().join("nested/main.scm")).unwrap();
    fixture.commit();
    failure(
        session.run(&["plugins", "update", "hello"], None),
        "resolve repository entrypoint",
    );
    assert!(session
        .plugin_cli(&["plugins", "status", "hello"])
        .contains(&v2));
    session.reload_plugin("nested", &nested, "nested v2 NESTED_CONFIG");
    fixture.write("v3");
    let v3 = fixture.commit();
    session.plugin_cli(&["plugins", "update", "hello"]);
    assert!(session
        .plugin_cli(&["plugins", "status", "hello"])
        .contains(&v3));
    session.reload_plugin("hello", &hello, "hello v3 CONFIGURED");
    session.reload_plugin("nested", &nested, "nested v3 NESTED_CONFIG");
    fixture.stop();
    assert!(session
        .plugin_cli(&["plugins", "status", "hello"])
        .contains(&v3));
    session.plugin_cli(&["plugins", "install", "hello"]);
    session.reload_plugin("hello", &hello, "hello v3 CONFIGURED");
    session.plugin_cli(&["action", "close-pane", "--pane-id", &nested]);
    success(session.run(&["action", "pane-wait", &nested, "--closed"], None));
    let offline = session.load_plugin("nested");
    session.rendered(&offline, "nested v3 NESTED_CONFIG");
}

#[test]
fn bundle_installation_preserves_unrelated_files_and_preflights_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("custom agent/skills");
    let install = |args: &[&str]| {
        command(dir.path())
            .args(["skills", "install", "--dest"])
            .arg(&dest)
            .env("CODEX_HOME", dir.path().join(".codex"))
            .args(args)
            .output()
            .unwrap()
    };
    assert!(install(&["--agent", "codex", "--dry-run"]).status.success());
    assert!(!dest.exists());
    assert!(install(&["--agent", "codex"]).status.success());
    for root in [".claude", ".codex", "opencode", "muse", ".gemini"] {
        assert!(
            !dir.path().join(root).exists(),
            "unexpected install: {root}"
        );
    }
    let names = success(
        command(dir.path())
            .args(["skills", "list"])
            .output()
            .unwrap(),
    );
    assert_eq!(names.as_array().unwrap().len(), 4);
    assert!(!names
        .as_array()
        .unwrap()
        .iter()
        .any(|name| name == "yinz-notes-todos"));
    for name in names.as_array().unwrap() {
        let path = dest.join(name.as_str().unwrap()).join("SKILL.md");
        let shown = command(dir.path())
            .args(["skills", "show", name.as_str().unwrap()])
            .output()
            .unwrap();
        assert!(shown.status.success());
        assert_eq!(std::fs::read(path).unwrap(), shown.stdout);
    }
    let extra = dest.join("yinz-agents/personal.md");
    std::fs::write(&extra, "mine").unwrap();
    assert!(install(&[]).status.success());
    let changed = dest.join("yinz-agents/SKILL.md");
    std::fs::write(&changed, "local edits").unwrap();
    std::fs::remove_file(dest.join("yinz-sessions/SKILL.md")).unwrap();
    assert!(!install(&[]).status.success());
    assert!(!dest.join("yinz-sessions/SKILL.md").exists());
    assert!(install(&["--force", "--dry-run"]).status.success());
    assert_eq!(std::fs::read_to_string(&changed).unwrap(), "local edits");
    assert!(install(&["--force"]).status.success());
    assert_eq!(std::fs::read_to_string(extra).unwrap(), "mine");
}

#[test]
fn manifest_cli_misnamed_kdl_recovery() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("panel.kdl"),
        "runner \"exec\"\ncommand \"true\"",
    )
    .unwrap();
    let url =
        url::Url::from_file_path(dir.path().join("panel.kdl").canonicalize().unwrap()).unwrap();
    for target in [
        &["--file", "./panel.kdl"][..],
        &["./panel.kdl"],
        &["file:./panel.kdl"],
        &[url.as_str()],
    ] {
        let mut check = command(dir.path());
        check.args(["plugins", "check"]).args(target);
        let text = check.output().unwrap();
        assert_eq!(text.status.code(), Some(1));
        let json = check.arg("--json").output().unwrap();
        assert_eq!(json.status.code(), Some(1));
        let report: Value = serde_json::from_slice(&json.stdout).unwrap();
        let diagnostics = report["diagnostics"].as_array().unwrap();
        assert_eq!(diagnostics.len(), 1);
        let message = diagnostics[0].as_str().unwrap();
        for part in [
            "panel.kdl",
            "named exactly plugin.kdl",
            "containing directory",
            ".scm, .ss or .sld",
        ] {
            assert!(message.contains(part), "{message}");
        }
        failure(text, message);
    }
    for path in ["./missing.kdl", "./panel.kdl/child.kdl"] {
        let native = std::fs::metadata(dir.path().join(path)).unwrap_err();
        // URL selection exhausts its search roots before reporting absence.
        let url_error = if native.kind() == std::io::ErrorKind::NotFound {
            "failed to find the plugin".to_owned()
        } else {
            native.to_string()
        };
        let direct_error = native.to_string();
        let relative = format!("file:{path}");
        let absolute = url::Url::from_file_path(dir.path().join(path)).unwrap();
        for (target, expected) in [
            (&[path][..], &direct_error),
            (&["--file", path], &direct_error),
            (&[relative.as_str()], &url_error),
            (&[absolute.as_str()], &url_error),
        ] {
            let mut check = command(dir.path());
            check.args(["plugins", "check"]).args(target);
            for out in [
                check.output().unwrap(),
                check.arg("--json").output().unwrap(),
            ] {
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(!stderr.contains("named exactly plugin.kdl"), "{stderr}");
                if target[0].starts_with("file:") {
                    assert!(stderr.contains("unsupported or missing source"), "{stderr}");
                }
                failure(out, expected);
            }
        }
    }
}

#[test]
fn plugin_check_targets_have_text_json_parity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("space name.scm");
    std::fs::write(
        root.join("config.kdl"),
        format!(
            "plugins {{ selected location=\"file:{}\"; }}\n",
            path.display()
        ),
    )
    .unwrap();
    let targets = [
        path.display().to_string(),
        "./space name.scm".into(),
        format!(
            "../{}/space name.scm",
            root.file_name().unwrap().to_str().unwrap()
        ),
        format!("file:{}", path.display()),
        format!("file://{}", path.display()),
        format!("file://{}", path.display()).replace(' ', "%20"),
        "file:./space name.scm".into(),
        "selected".into(),
    ];
    for (source, valid) in [("(define value 1)", true), ("(define value", false)] {
        std::fs::write(&path, source).unwrap();
        for target in &targets {
            for json in [false, true] {
                let mut cmd = command(&root);
                cmd.args(["--config", "config.kdl", "plugins", "check", target]);
                if json {
                    cmd.arg("--json");
                }
                let out = cmd.output().unwrap();
                assert_eq!(
                    out.status.success(),
                    valid,
                    "{target}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                if json {
                    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
                    assert_eq!(report["diagnostics"].as_array().unwrap().is_empty(), valid);
                } else if valid {
                    assert!(String::from_utf8_lossy(&out.stdout).contains("checks successfully"));
                }
            }
        }
    }
    std::fs::write(
        &path,
        "(define (ask permissions) (yinz-wait-for-permissions permissions))",
    )
    .unwrap();
    for json in [false, true] {
        let mut cmd = command(&root);
        cmd.args(["--config", "config.kdl", "plugins", "check", "selected"]);
        if json {
            cmd.arg("--json");
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        if json {
            let report: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert!(!report["warnings"].as_array().unwrap().is_empty());
            assert!(out.stderr.is_empty());
        } else {
            assert!(String::from_utf8_lossy(&out.stderr).contains("computed permission"));
            assert!(!String::from_utf8_lossy(&out.stdout).contains("computed permission"));
        }
    }
    std::fs::remove_file(path).unwrap();
    for target in &targets {
        for json in [false, true] {
            let mut cmd = command(&root);
            cmd.args(["--config", "config.kdl", "plugins", "check", target]);
            if json {
                cmd.arg("--json");
            }
            let out = cmd.output().unwrap();
            assert!(!out.status.success());
            assert!(out.stdout.is_empty());
            assert!(!out.stderr.is_empty());
        }
    }
}

#[test]
fn plugin_cli_targets_resolve_managed_names_and_explicit_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let managed = root.join("managed");
    std::fs::create_dir_all(managed.join("folder")).unwrap();
    std::fs::create_dir(root.join("folder")).unwrap();
    for name in [
        "foo.scm",
        "folder/foo.scm",
        "selected.scm",
        "builtin.scm",
        "wasm.scm",
    ] {
        std::fs::write(managed.join(name), "(define valid 1)").unwrap();
        std::fs::write(root.join(name), "(define invalid").unwrap();
    }
    std::fs::write(managed.join("fallback.scm"), "(define valid 1)").unwrap();
    std::fs::write(root.join("config.kdl"), format!("user_plugin_dir \"{}\"\nplugins {{ fallback location=\"file:fallback.scm\"; selected location=\"file:{}\"; builtin location=\"yinz:tab-bar\"; wasm location=\"file:missing.wasm\"; }}\n", managed.display(), root.join("selected.scm").display())).unwrap();
    for name in ["foo", "foo.scm", "folder/foo", "fallback"] {
        let report = success(
            command(root)
                .args(["--config", "config.kdl", "plugins", "check", name, "--json"])
                .output()
                .unwrap(),
        );
        assert!(report["diagnostics"].as_array().unwrap().is_empty());
    }
    let out = command(root)
        .args([
            "--config",
            "config.kdl",
            "plugins",
            "check",
            "selected",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!report["diagnostics"].as_array().unwrap().is_empty());
    for alias in ["builtin", "wasm"] {
        failure(
            command(root)
                .args(["--config", "config.kdl", "plugins", "check", alias])
                .output()
                .unwrap(),
            "unsupported",
        );
    }
    success(
        command(root)
            .args([
                "--config",
                "config.kdl",
                "plugins",
                "check",
                "./managed/selected.scm",
                "--json",
            ])
            .output()
            .unwrap(),
    );
}

#[test]
fn plugin_reload_explicit_targets_preserve_instance() {
    let session = Session::with_setup(|dir| {
        let path = dir.join("space #?%23 name.scm");
        std::fs::write(
            &path,
            r#"(yinz-declare-pane) (define (render rows columns) "VERSION_0")"#,
        )
        .unwrap();
        std::fs::write(dir.join("config.kdl"), format!("load_plugins clear-defaults=true {{}}\ndetachable_panes false\nplugins {{ selected location=\"{}\" {{ greeting \"CONFIGURED\"; }}; }}\n", url::Url::from_file_path(&path).unwrap())).unwrap();
        std::fs::write(
            dir.join("layout.kdl"),
            "layout { pane { plugin location=\"selected\"; }; pane command=\"/bin/sh\"; }\n",
        )
        .unwrap();
    });
    let path = session.0.path().join("space #?%23 name.scm");
    let pane = session.plugin_pane("selected");
    session.rendered(&pane, "VERSION_0");
    let targets = [
        "selected".into(),
        path.display().to_string(),
        "./space #?%23 name.scm".into(),
        format!(
            "../{}/space #?%23 name.scm",
            session.0.path().file_name().unwrap().to_str().unwrap()
        ),
        format!("file:{}", url::Url::from_file_path(&path).unwrap().path()),
        url::Url::from_file_path(&path).unwrap().to_string(),
        "file:./space #?%23 name.scm".into(),
    ];
    for (index, target) in targets.iter().enumerate() {
        let content = format!("VERSION_{}", index + 1);
        std::fs::write(&path, format!(r#"(yinz-declare-pane) (define greeting "") (define (load config) (set! greeting (hash-ref config "greeting"))) (define (render rows columns) (string-append "{content} " greeting))"#)).unwrap();
        session.plugin_cli(&["plugins", "reload", target]);
        session.rendered(&pane, &format!("{content} CONFIGURED"));
        assert_eq!(session.plugin_pane("selected"), pane);
    }
}

#[test]
fn plugin_cli_reports_and_stops_a_failed_description() {
    let session = Session::with_setup(|dir| {
        std::fs::write(
            dir.join("description.scm"),
            r#"(set! yinz-worker-names (lambda () (make-string 10000 #\x)))"#,
        )
        .unwrap();
    });
    let started = success(session.run(&["plugins", "start", "./description.scm", "--json"], None));
    let id = started["plugins"][0]["id"].as_u64().unwrap();
    let target = format!("plugin_{id}");
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    let error = loop {
        let list = success(session.run(&["plugins", "list", "--running", "--json"], None));
        let status = list["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|plugin| plugin["id"] == id)
            .unwrap();
        if status["state"] == "failed" {
            break status["latest_error"].as_str().unwrap().to_owned();
        }
        assert!(std::time::Instant::now() < deadline, "{status}");
    };
    assert!(error.contains("description.scm"));
    assert!(error.contains("reading Steel worker names"));
    assert!(error.contains("invalid type: string"));
    assert!(error.contains("[elided]"));
    assert!(error.ends_with("expected a sequence"));
    let log = success(session.run(&["plugins", "log", &target, "--json"], None));
    assert!(log["runtime"]
        .as_str()
        .unwrap()
        .starts_with(&format!("{target}: failed")));
    let stopped = success(session.run(&["plugins", "stop", &target, "--json"], None));
    assert_eq!(stopped["plugins"][0]["id"], id);
    assert_eq!(stopped["plugins"][0]["state"], "stopped");
    assert_eq!(stopped["plugins"][0]["latest_error"], error);
    let list = success(session.run(&["plugins", "list", "--running", "--json"], None));
    assert!(list["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .all(|plugin| plugin["id"] != id));
}

#[test]
fn plugin_logs_from_native_cwd_keep_history_with_selected_session() {
    use nix::libc;
    use std::{ffi::OsStr, fs, os::unix::ffi::OsStrExt};
    use yinz_server::plugin_authoring::LogIdentity;
    use yinz_types::input::layout::RunPluginLocation;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let cwd = root.join(OsStr::from_bytes(b"\xff"));
    match fs::create_dir(&cwd) {
        Ok(()) => {},
        Err(error) if matches!(error.raw_os_error(), Some(libc::EILSEQ | libc::EINVAL)) => return,
        Err(error) => panic!("creating {cwd:?}: {error}"),
    }
    let session = Session::new();
    // Keep the CLI's history separate from the running server's log.
    let log = root.join(format!("yinz-{}/yinz-log", nix::unistd::Uid::current()));
    fs::create_dir_all(&log).unwrap();
    let marker = |dir: &Path| {
        let path = dir.join("keys.scm");
        fs::write(&path, "(void)").unwrap();
        LogIdentity::new(&RunPluginLocation::File(path.clone()), &path, dir).marker()
    };
    let local = marker(&cwd);
    fs::write(
        log.join("yinz.log"),
        format!("{local}\n{}\n", marker(&root)),
    )
    .unwrap();
    let query = |extra: &[&str]| {
        session
            .cmd(&["plugins", "log", "./keys.scm", "--json"])
            .current_dir(&cwd)
            .env("TMPDIR", &root)
            .args(extra)
            .output()
            .unwrap()
    };
    let result = success(query(&[]));
    let runtime = result["runtime"].as_str().unwrap();
    assert!(
        runtime.contains("runtime status unknown") && runtime.contains("encode data request"),
        "{runtime}"
    );
    assert_eq!(result["historical"], true);
    assert_eq!(result["output"], format!("{local}\n"));
    failure(
        query(&["--configuration-json", "[]"]),
        "--configuration-json must be an object",
    );
}

#[test]
fn plugin_logs_use_resolved_managed_source_after_deletion() {
    let session = Session::with_setup(|dir| {
        let managed = dir.join("managed #%");
        std::fs::create_dir(&managed).unwrap();
        std::fs::write(
            managed.join("keys.scm"),
            r#"(define (load config) (yinz-log "MANAGED_KEYS_LOADED"))"#,
        )
        .unwrap();
        let config = std::fs::read_to_string(dir.join("config.kdl")).unwrap();
        std::fs::write(
            dir.join("config.kdl"),
            format!(
                "user_plugin_dir \"{}\"\n{}",
                managed.display(),
                config
                    .replace(
                        "plugins {",
                        "plugins { selected location=\"file:keys.scm\";"
                    )
                    .replace(
                        "load_plugins clear-defaults=true {",
                        "load_plugins clear-defaults=true { selected;"
                    )
            ),
        )
        .unwrap();
    });
    let source = session.0.path().join("managed #%/keys.scm");
    let location = url::Url::from_file_path(source.canonicalize().unwrap())
        .unwrap()
        .to_string();
    let status = success(session.run(&["plugins", "list", "--running", "--json"], None));
    let plugin = status["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["location"].as_str().unwrap().ends_with("keys.scm"))
        .unwrap();
    assert_eq!(plugin["location"], location);
    let id = format!("plugin_{}", plugin["id"].as_u64().unwrap());
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    loop {
        let log = success(session.run(&["plugins", "log", &id, "--json"], None));
        if log["output"]
            .as_str()
            .unwrap()
            .contains("MANAGED_KEYS_LOADED")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "plugin did not log its load: {log}"
        );
    }
    for deleted in [false, true] {
        if deleted {
            std::fs::remove_file(&source).unwrap();
        }
        for target in ["keys", "selected", id.as_str()] {
            let log = success(session.run(&["plugins", "log", target, "--json"], None));
            assert!(log["runtime"].as_str().unwrap().starts_with(&id), "{log}");
            assert!(
                log["output"]
                    .as_str()
                    .unwrap()
                    .contains("MANAGED_KEYS_LOADED"),
                "{log}"
            );
        }
        let status = success(session.run(&["plugins", "list", "--running", "--json"], None));
        let current = status["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|current| current["id"] == plugin["id"])
            .unwrap();
        assert_eq!(current["location"], location);
    }
}

#[test]
fn plugin_reload_headless_reserved_paths_preserve_instance() {
    fn write_source(path: &Path, version: usize) {
        std::fs::write(path, format!(r#"(define (load config) (yinz-log (string-append "RELOAD_STATE " (yinz-json-string (hash "version" {version} "id" (hash-ref (yinz-command "GetPluginIds") "plugin_id") "greeting" (if (hash-contains? config "greeting") (hash-ref config "greeting") ""))))))"#)).unwrap();
    }
    fn loaded(session: &Session, target: &str, version: usize) -> Value {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            let log = session.plugin_cli(&["plugins", "log", target, "--lines", "100"]);
            for line in log.lines() {
                if let Some((_, state)) = line.split_once("RELOAD_STATE ") {
                    let state: Value = serde_json::from_str(state).unwrap();
                    if state["version"] == version {
                        return state;
                    }
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "plugin version {version} did not load: {log}"
            );
        }
    }
    let session = Session::with_setup(|dir| {
        std::fs::create_dir(dir.join("plugins")).unwrap();
        std::os::unix::fs::symlink(dir.join("plugins"), dir.join("linked")).unwrap();
        let path = dir.join("linked/space #?%23 name.scm");
        write_source(&path, 0);
        let config = std::fs::read_to_string(dir.join("config.kdl")).unwrap();
        std::fs::write(
            dir.join("config.kdl"),
            config
                .replace(
                    "plugins {",
                    &format!(
                        "plugins {{ selected location=\"{}\" {{ greeting \"CONFIGURED\"; }};",
                        url::Url::from_file_path(&path).unwrap()
                    ),
                )
                .replace(
                    "load_plugins clear-defaults=true {",
                    "load_plugins clear-defaults=true { selected;",
                ),
        )
        .unwrap();
    });
    let path = session.0.path().join("linked/space #?%23 name.scm");
    let canonical = path.canonicalize().unwrap();
    let initial = loaded(&session, "selected", 0);
    let initial_panes = success(session.run(&["action", "list-panes", "--json"], None));
    assert_eq!(initial["greeting"], "CONFIGURED");
    let targets = [
        path.display().to_string(),
        canonical.display().to_string(),
        "./linked/space #?%23 name.scm".into(),
        format!("file:{}", url::Url::from_file_path(&path).unwrap().path()),
        url::Url::from_file_path(&canonical).unwrap().to_string(),
        "selected".into(),
    ];
    for (index, target) in targets.iter().enumerate() {
        write_source(&path, index + 1);
        let reply =
            success(session.run(&["plugins", "reload", target, "--headless", "--json"], None));
        assert_eq!(reply["plugins"][0]["id"], initial["id"], "{reply}");
        let state = loaded(&session, "selected", index + 1);
        assert_eq!(state["id"], initial["id"]);
        assert_eq!(state["greeting"], "CONFIGURED");
    }
    // Missing reloads fail. Explicit start supplies the new background identity.
    let missing = session.0.path().join("new.scm");
    write_source(&missing, 100);
    let target = missing.to_str().unwrap();
    let missing_reply = session.run(&["plugins", "reload", target, "--headless", "--json"], None);
    assert!(!missing_reply.status.success());
    let missing_reply: Value = serde_json::from_slice(&missing_reply.stdout).unwrap();
    assert!(missing_reply["error"]
        .as_str()
        .unwrap()
        .contains("not loaded; use plugins start"));
    let reply = success(session.run(&["plugins", "start", target, "--json"], None));
    assert!(reply["plugins"][0]["background"].as_bool().unwrap());
    let original = loaded(&session, target, 100);
    write_source(&missing, 101);
    let reply = success(session.run(&["plugins", "reload", target, "--headless", "--json"], None));
    assert_eq!(reply["plugins"][0]["id"], original["id"]);
    assert_eq!(loaded(&session, target, 101)["id"], original["id"]);
    // The source declares no pane, so neither the start nor the reload adds a pane record.
    let panes = success(session.run(&["action", "list-panes", "--json"], None));
    assert_eq!(
        panes.as_array().unwrap().len(),
        initial_panes.as_array().unwrap().len(),
        "headless plugin gained a pane: {panes}"
    );
    assert!(
        !panes
            .as_array()
            .unwrap()
            .iter()
            .any(|pane| pane["is_plugin"] == true
                && (pane["id"] == original["id"] || pane["id"] == initial["id"])),
        "headless reload opened a pane: {panes}"
    );
    let duplicate = success(session.run(
        &[
            "plugins",
            "start",
            canonical.to_str().unwrap(),
            "--configuration-json",
            "{}",
            "--json",
        ],
        None,
    ));
    let ambiguous = session.run(
        &["plugins", "log", canonical.to_str().unwrap(), "--json"],
        None,
    );
    assert!(!ambiguous.status.success());
    let ambiguous: Value = serde_json::from_slice(&ambiguous.stdout).unwrap();
    assert!(ambiguous["error"].as_str().unwrap().contains("ambiguous"));
    let duplicate_id = format!("plugin_{}", duplicate["plugins"][0]["id"].as_u64().unwrap());
    let stopped = success(session.run(&["plugins", "stop", &duplicate_id, "--json"], None));
    assert_eq!(stopped["plugins"][0]["state"], "stopped");
    let builtin = success(session.run(&["plugins", "log", "yinz:agent-opencode", "--json"], None));
    assert!(builtin["runtime"].as_str().unwrap().starts_with("plugin_"));
}

#[path = "agent_theme_launch.rs"]
mod agent_theme_launch;

#[test]
fn attached_client_capture_keeps_only_the_byte_tail() {
    let output = Watched::default();
    let mut input = vec![b'x'; ATTACH_OUTPUT_LIMIT + 1024];
    input.extend_from_slice(b"last bytes");
    capture_tail(input.as_slice(), &output);
    assert_eq!(*output.lock(), input[input.len() - ATTACH_OUTPUT_LIMIT..]);
}

#[test]
fn attached_client_capture_retains_early_exit_output() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "printf 'attachment failed'; exit 23"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let output = Watched::default();
    let captured = output.clone();
    let stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || capture_tail(stdout, &captured));
    let mut client = AttachedClient(child, Some(reader), output);
    assert_eq!(client.0.wait().unwrap().code(), Some(23));
    client.1.take().unwrap().join().unwrap();
    assert_eq!(*client.2.lock(), b"attachment failed");
}

#[path = "terminal_startup_size.rs"]
mod terminal_startup_size;

fn verified_repl_session() -> Session {
    Session::start_with_command(
        |dir, start| {
            // Use the server's verified running image for Steel's compact capture transport.
            start.env_remove("YINZ_COMPILATION_WORKER");
            let config = dir.join("config.kdl");
            let contents = std::fs::read_to_string(&config).unwrap();
            std::fs::write(
                config,
                contents.replace("detachable_panes false", "detachable_panes true"),
            )
            .unwrap();
        },
        true,
    )
}

#[test]
fn repl_verified_server_combines_eval_and_poll_output() {
    let session = verified_repl_session();
    let expression = r#"(begin (display "eval-")
        (%async-enqueue %async-client #f (lambda () (display "poll-"))) 42)"#;
    let reply = session.run(&["repl", "--eval", expression], None);
    assert!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );
    assert_eq!(reply.stdout, b"eval-poll-42\n");
}

#[test]
fn repl_oversized_reply_keeps_session() {
    let session = verified_repl_session();
    let reply = session.run(&["repl","--eval",r#"(begin (display "kept")
        (%async-enqueue %async-client #f (lambda () (display (make-string 16777216 (integer->char 0))))) 42)"#],None);
    assert!(
        reply.status.success(),
        "{}",
        String::from_utf8_lossy(&reply.stderr)
    );
    assert_eq!(reply.stdout, b"kept42\n");
    let reply = session.run(
        &["repl"],
        Some(
            r#"(begin
        (%async-enqueue %async-client #f (lambda () (display "poll-ok") (error "poll-failed")))
        (display (make-string 16777216 (integer->char 0))) 42)"#,
        ),
    );
    assert!(!reply.status.success());
    assert_eq!(reply.stdout, b"poll-ok");
    assert!(String::from_utf8_lossy(&reply.stderr).contains("poll-failed"));

    let reference = session.0.path().join("repl.ref");
    let pane = session.run(
        &[
            "action",
            "new-pane",
            "--",
            "/bin/sh",
            "-c",
            r#"printf %s "$YINZ_PANE_REF" > "$1"; exec "$2" repl"#,
            "repl",
            reference.to_str().unwrap(),
            env!("CARGO_BIN_EXE_yinz"),
        ],
        None,
    );
    assert!(
        pane.status.success(),
        "{}",
        String::from_utf8_lossy(&pane.stderr)
    );
    let pane = std::str::from_utf8(&pane.stdout).unwrap().trim();
    let wait = |text: &str| {
        // pane-wait matches physical rows. Check the complete diagnostic
        // across soft wraps after observing its final words.
        let observed =
            success(session.run(&["action", "pane-wait", pane, "--contains", text], None));
        observed["viewport"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line.as_str().unwrap())
            .collect::<String>()
    };
    wait("Connected to Yinz session portable-test.");
    let reference = std::fs::read_to_string(reference).unwrap();
    assert!(!reference.is_empty());
    let send = |input: &str| {
        let result = command(session.0.path())
            .env("YINZ_PANE_REF", &reference)
            .args(["action", "write-chars", "--pane-id", pane, input])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    send("(define runs 0)\n(begin (set! runs (+ runs 1)) (display (make-string 16777216 (integer->char 0))) 42)\n");
    assert!(wait("96 MiB").contains("result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB"));
    send("(display \"recovered=\") (+ 100 runs)\n");
    wait("recovered=101");
    send("(begin (set! runs (+ runs 1)) (display (make-string 6291456 (integer->char 0))) (%async-enqueue %async-client #f (lambda () (display (make-string 6291456 (integer->char 0))))) 42)\n");
    assert!(wait("IPC limit").contains("REPL reply exceeds the 64 MiB IPC limit"));
    send("(display \"recovered=\") (+ 100 runs)\n");
    wait("recovered=102");
    send(":quit\n");
}

#[test]
fn v1_repl_short_eval_with_session_host_access() {
    let session = Session::new();
    let expression = r#"(if (number? (hash-ref (yinz-command "GetPluginIds") "plugin_id")) (+ 20 22) (error "missing plugin ID"))"#;
    assert_eq!(
        success(session.run(&["repl", "-e", expression], None)),
        json!(42)
    );
}

#[test]
fn v1_repl_reports_missing_eval_capability() {
    let session = Session::start_with_command(
        |dir, start| {
            // Only the REPL should launch the strict peer with no capabilities.
            std::fs::write(
                dir.join("config.kdl"),
                "detachable_panes false\nload_plugins clear-defaults=true\n",
            )
            .unwrap();
            let worker = dir.join("v1_peer");
            std::fs::write(
                worker.with_extension("py"),
                include_str!("../../yinz-plugin-host/src/unit/v1_peer.py"),
            )
            .unwrap();
            yinz_test_support::write_warm_script(&worker, r#"exec python3 -I -B "$0.py""#);
            start
                .env("YINZ_COMPILATION_WORKER", &worker)
                .env("YINZ_TEST_WORKER_GENERATION", &worker);
        },
        false,
    );
    let out = session.run(&["repl", "-e", "42"], None);
    failure(out, "runner strict 1 lacks capability eval");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod manifests {
    use super::*;
    use nix::{
        sys::signal::{kill, killpg, Signal},
        unistd::Pid,
    };
    use std::fs;

    fn cli(root: &Path, args: &[&str]) -> Command {
        let mut cmd = command(root);
        cmd.args(["--config", "config.kdl", "plugins"]).args(args);
        cmd
    }

    fn exercise_scheme_destination(root: &Path, name: &str, path: &Path) {
        let run = |args: &[&str]| cli(root, args).output().unwrap();
        fs::write(root.join("source.scm"), "(define value 1)\n").unwrap();
        let replacing = path.exists();
        let written = run(&["write", name, "--overwrite", "--file", "source.scm"]);
        let stderr = String::from_utf8_lossy(&written.stderr);
        assert!(written.status.success(), "{stderr}");
        assert_eq!(stderr.contains("kept the version it replaced"), replacing);
        assert_eq!(fs::read_to_string(path).unwrap(), "(define value 1)\n");
        output_text(run(&["format", name, "--check"]));
        fs::write(
            root.join("changes.json"),
            r#"[{"old_string":"value 1","new_string":"value 2"}]"#,
        )
        .unwrap();
        success(run(&["edit", name, "--file", "changes.json"]));
        assert!(fs::read_to_string(path).unwrap().contains("value 2"));
        fs::write(
            path.with_extension("test.scm"),
            r#"(test "ok" (lambda () (assert #t)))"#,
        )
        .unwrap();
        assert_eq!(
            success(run(&["test", name, "--kind", "unit", "--json"]))["tests"][0]["status"],
            "passed"
        );
    }

    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let peer = std::env::var("YINZ_TEST_V1_RUNNER").unwrap();
        fs::create_dir_all(root.join("plugins/demo")).unwrap();
        fs::write(
            root.join("config.kdl"),
            format!(
                r#"user_plugin_dir "{0}/plugins"
plugin_runners {{
  custom "{peer}" "probe-ok" "two words" {{
    env {{ MANIFEST_OVERLAY "yes"; MANIFEST_START_MARKER "{0}/started"; }}
  }}
}}
plugins {{
  chosen location="file:{0}/plugins/demo" {{ hide "yes"; }}
  fallback location="file:demo" {{ hide "yes"; }}
  local repo="{0}/plugins" entrypoint="demo/plugin.kdl"
  pinned repo="https://example.invalid/demo.git" entrypoint="demo/plugin.kdl" {{ hide "yes"; }}
}}
"#,
                root.display()
            ),
        )
        .unwrap();
        fs::write(root.join("plugins/demo.scm"), "(define value 1)\n").unwrap();
        fs::write(root.join("plugins/demo/entry"), "entry").unwrap();
        fs::write(root.join("plugins/demo/plugin.kdl"),"runner \"custom\"\nentrypoint \"entry\"\npane unless=\"hide\" value=\"yes\"\nworkers \"job\"\npermissions \"ReadFiles\"").unwrap();
        dir
    }

    #[test]
    fn manifest_cli_direct_scheme_link_preserves_manifest_leaf_rules() {
        use std::os::unix::fs::symlink;
        let dir = fixture();
        let root = dir.path().canonicalize().unwrap();
        let link = root.join("current");
        symlink("plugins/demo.scm", &link).unwrap();
        let url = format!("file:{}", link.display());
        let run = |args: &[&str]| cli(&root, args).output().unwrap();
        let text = output_text(run(&["check", &url]));
        assert!(text.contains("demo.scm checks successfully"), "{text}");
        assert_eq!(
            success(run(&["check", &url, "--json"]))["diagnostics"],
            json!([])
        );

        let leaf = root.join("plugin.kdl");
        symlink("plugins/demo.scm", &leaf).unwrap();
        failure(
            run(&["check", &format!("file:{}", leaf.display())]),
            "without following symlinks",
        );
    }

    #[test]
    fn manifest_cli_unit_discovers_scheme_in_lua_directory() {
        let dir = fixture();
        let root = dir.path();
        let suite = root.join("demo.lua");
        fs::create_dir(&suite).unwrap();
        fs::write(
            suite.join("example.test.scm"),
            r#"(test "example" (lambda () (assert #t)))"#,
        )
        .unwrap();
        let run = || {
            cli(
                root,
                &["test", "--file", "./demo.lua", "--kind", "unit", "--json"],
            )
            .output()
            .unwrap()
        };
        let report = success(run());
        assert_eq!(report["tests"][0]["status"], "passed");

        fs::copy(
            root.join("plugins/demo/plugin.kdl"),
            suite.join("plugin.kdl"),
        )
        .unwrap();
        // A mixed collection still runs its Steel units. With no unit suite
        // left, retain the offline diagnostic for the manifest runner.
        assert_eq!(success(run())["tests"][0]["status"], "passed");
        fs::remove_file(suite.join("example.test.scm")).unwrap();
        failure(run(), "custom");
    }

    #[test]
    fn manifest_cli_lua_directory_requires_explicit_manifest() {
        let dir = fixture();
        let root = dir.path();
        let plugins = root.join("plugins");
        fs::rename(plugins.join("demo"), plugins.join("demo.lua")).unwrap();
        fs::write(
            plugins.join("demo.lua/plugin.kdl"),
            "runner \"custom\"\nentrypoint \"entry\"",
        )
        .unwrap();
        let check = |args: &[&str]| {
            command(root)
                .current_dir(&plugins)
                .args(["--config", "../config.kdl", "plugins", "check"])
                .args(args)
                .output()
                .unwrap()
        };
        for target in [
            &["demo.lua"][..],
            &["./demo.lua"],
            &["--file", "demo.lua"],
            &["file:./demo.lua"],
        ] {
            failure(check(target), "Lua plugins are no longer supported");
            let out = check(&[target, &["--handshake", "--json"]].concat());
            assert!(!out.status.success(), "{out:?}");
            let report: Value = serde_json::from_slice(&out.stdout).unwrap();
            let message = report["diagnostics"][0].as_str().unwrap();
            assert!(message.contains("migrate to Steel Scheme"), "{message}");
        }
        assert!(!root.join("started").exists());
        success(check(&["./demo.lua/plugin.kdl", "--handshake", "--json"]));
        assert!(root.join("started").exists());
    }

    #[test]
    fn manifest_cli_directory_named_like_manifest() {
        let dir = fixture();
        let root = dir.path();
        let run = |args: &[&str]| cli(root, args).output().unwrap();
        fs::rename(root.join("plugins/demo"), root.join("plugin.kdl")).unwrap();
        for args in [
            &["check", "./plugin.kdl"][..],
            &["check", "--file", "./plugin.kdl"],
            &["check", "file:./plugin.kdl"],
        ] {
            assert!(output_text(run(args)).contains("runner custom"));
        }
        failure(run(&["format", "--file", "./plugin.kdl"]), "custom");
        failure(
            run(&["test", "--file", "./plugin.kdl", "--kind", "unit"]),
            "custom",
        );
        fs::rename(root.join("plugin.kdl"), root.join("real")).unwrap();
        std::os::unix::fs::symlink("real", root.join("plugin.kdl")).unwrap();
        for args in [
            &["check", "./plugin.kdl"][..],
            &["check", "--file", "./plugin.kdl"],
            &["check", "file:./plugin.kdl"],
        ] {
            failure(run(args), "without following symlinks");
        }
    }

    #[test]
    fn manifest_cli_scheme_selection_errors_precede_json() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let run = |args: &[&str]| cli(root, args).output().unwrap();
        fs::write(root.join("old"), "former directory").unwrap();
        let long = format!("{}.scm", "a".repeat(252));
        fs::write(
            root.join("config.kdl"),
            format!(
                r#"user_plugin_dir "{}"
plugins {{ unavailable location="file:./{long}"; }}"#,
                root.display()
            ),
        )
        .unwrap();
        let too_long = std::io::Error::from_raw_os_error(nix::libc::ENAMETOOLONG).to_string();
        failure(run(&["check", "unavailable", "--json"]), &too_long);
        failure(
            run(&["write", "unavailable", "--file", "missing"]),
            &too_long,
        );
        for (path, errno) in [
            ("old/demo.scm", nix::libc::ENOTDIR),
            (long.as_str(), nix::libc::ENAMETOOLONG),
        ] {
            let reason = std::io::Error::from_raw_os_error(errno).to_string();
            let url = format!("file:./{path}");
            for args in [
                &["check", &url, "--json"][..],
                &["check", "--file", path, "--json"],
                &["check", &format!("./{path}"), "--json"],
            ] {
                let out = run(args);
                assert!(
                    String::from_utf8_lossy(&out.stderr).contains(path),
                    "{out:?}"
                );
                failure(out, &reason);
            }
        }
        failure(
            run(&["check", "folder/sub/demo.scm", "--json"]),
            "at most one folder",
        );

        // Once a directory is selected, the child manifest owns the diagnostic.
        fs::create_dir(root.join("demo.scm")).unwrap();
        fs::write(root.join("demo.scm/plugin.kdl"), "invalid").unwrap();
        for args in [
            &["check", "file:./demo.scm", "--json"][..],
            &["check", "--file", "demo.scm", "--json"],
            &["check", "./demo.scm", "--json"],
        ] {
            let out = run(args);
            assert!(!out.status.success());
            let report: Value = serde_json::from_slice(&out.stdout).unwrap();
            let diagnostic = report["diagnostics"][0].as_str().unwrap();
            assert!(
                diagnostic.contains("plugin.kdl") && diagnostic.contains("unknown manifest field")
            );
        }
    }

    #[test]
    fn manifest_cli_stale_alias_keeps_managed_scheme_destination() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let managed = root.join("managed");
        fs::create_dir(&managed).unwrap();
        fs::write(root.join("old"), "former directory").unwrap();
        fs::write(
            root.join("config.kdl"),
            format!(
                r#"user_plugin_dir "{}"
plugins {{
  wasm location="file:missing.wasm"
  stale location="file:{}/old/demo.scm"
  broken location="file:{}/old/plugin.kdl"
}}
"#,
                managed.display(),
                root.display(),
                root.display()
            ),
        )
        .unwrap();
        let run = |args: &[&str]| cli(&root, args).output().unwrap();
        let reason = std::io::Error::from_raw_os_error(nix::libc::ENOTDIR).to_string();
        for name in ["wasm", "stale", "broken"] {
            fs::write(managed.join(format!("{name}.scm")), "(define valid 1)").unwrap();
        }
        failure(run(&["check", "wasm"]), "unsupported");
        failure(run(&["check", "stale"]), &reason);
        let stale = run(&["check", "stale", "--json"]);
        assert!(String::from_utf8_lossy(&stale.stderr).contains("demo.scm"));
        failure(stale, &reason);
        let broken = run(&["check", "broken", "--json"]);
        assert!(!broken.status.success());
        let report: Value = serde_json::from_slice(&broken.stdout).unwrap();
        let diagnostic = report["diagnostics"][0].as_str().unwrap();
        assert!(diagnostic.contains("plugin.kdl") && diagnostic.contains(&reason));
        failure(run(&["write", "broken", "--file", "missing"]), &reason);
        for name in ["wasm", "stale"] {
            let path = managed.join(format!("{name}.scm"));
            exercise_scheme_destination(&root, name, &path);
            let destination = managed.join(name);
            fs::create_dir(&destination).unwrap();
            fs::write(destination.join("plugin.kdl"), "invalid").unwrap();
            failure(
                run(&["write", name, "--file", "missing"]),
                "unknown manifest field",
            );
        }
    }

    #[test]
    fn manifest_cli_alias_manifest_errors_precede_input() {
        let dir = fixture();
        let root = dir.path();
        let run = |args: &[&str]| cli(root, args).output().unwrap();
        let file = root.join("plugins/demo/plugin.kdl");
        fs::write(&file, "invalid").unwrap();
        failure(
            run(&["edit", "chosen", "--file", "missing"]),
            "unknown manifest field",
        );
        fs::remove_file(file).unwrap();
        failure(
            run(&["write", "chosen", "--file", "missing"]),
            "expected manifest",
        );
    }

    #[test]
    fn manifest_cli_diagnostics_and_runner_recovery() {
        let dir = fixture();
        let root = dir.path();
        let file = root.join("plugins/demo/plugin.kdl");
        let diagnostic = |args: &[&str]| {
            let out = cli(root, args).output().unwrap();
            assert!(!out.status.success(), "{args:?}");
            if args.contains(&"--json") {
                let report: Value = serde_json::from_slice(&out.stdout).unwrap();
                let errors = report["diagnostics"].as_array().unwrap();
                assert_eq!(errors.len(), 1, "{report}");
                errors[0].as_str().unwrap().to_owned()
            } else {
                String::from_utf8(out.stderr).unwrap()
            }
        };
        fs::write(&file, "invalid").unwrap();
        for args in [
            &["format", "demo", "--check"][..],
            &["write", "demo", "--file", "missing"],
            &["edit", "demo", "--file", "missing"],
            &["test", "demo", "--kind", "unit"],
            &["check", "demo"],
            &["check", "demo", "--json"],
        ] {
            let msg = diagnostic(args);
            for part in [
                "plugins/demo/plugin.kdl",
                "at byte 0",
                "unknown manifest field",
                "expected",
            ] {
                assert_eq!(msg.matches(part).count(), 1, "{args:?}: {msg}");
            }
        }
        fs::write(&file, "runner \"Custom\"\nentrypoint \"entry\"").unwrap();
        for names in [r#"["custom"]"#, "[]"] {
            if names == "[]" {
                fs::write(root.join("config.kdl"), "user_plugin_dir \"./plugins\"").unwrap();
            }
            for args in [&["check", "demo"][..], &["check", "demo", "--json"]] {
                let msg = diagnostic(args);
                assert!(
                    msg.contains("unknown plugin runner \"Custom\"")
                        && msg.contains("plugin_runners")
                        && msg.contains(&format!("Configured runners: {names}")),
                    "{msg}"
                );
            }
        }
    }

    #[test]
    fn manifest_cli_selection_reports_and_refusals() {
        let dir = fixture();
        let root = dir.path();
        let run = |args: &[&str]| cli(root, args).output().unwrap();
        let folder = root.join("plugins/demo");
        let file = folder.join("plugin.kdl");
        let original = fs::read(&file).unwrap();
        for name in [
            "demo",
            "demo/plugin.kdl",
            "./plugins/demo",
            "file:./plugins/demo/plugin.kdl",
            "file:demo",
            "file:demo/plugin.kdl",
            "chosen",
            "local",
        ] {
            let r = success(run(&["check", name, "--json"]));
            assert_eq!(r["pane"], "unless hide=yes");
            assert_eq!(r["permissions"], json!(["ReadFiles"]));
            assert_eq!(r["outline"][1]["text"], "worker job");
            assert!(r.get("formatted_source").is_none());
        }
        let text = output_text(run(&["check", "--file", "plugins/demo"]));
        for part in [
            "runner custom",
            "worker job",
            "ReadFiles",
            "pane: unless hide=yes",
        ] {
            assert!(text.contains(part), "{text}");
        }
        fs::write(root.join("plugins/plugin.kdl"), "invalid").unwrap();
        let listing = success(run(&["list"]));
        assert_eq!(listing["manifests"][0]["runner"], "custom");
        let diagnostic = listing["manifests"][1]["diagnostic"].as_str().unwrap();
        for part in [
            "plugins/plugin.kdl",
            "at byte",
            "unknown manifest field",
            "expected",
        ] {
            assert_eq!(diagnostic.matches(part).count(), 1, "{diagnostic}");
        }
        assert_eq!(listing["files"].as_array().unwrap().len(), 3);
        fs::write(&file, "runner \"custom\"\nentrypoint \"absent\"").unwrap();
        // A shared file description lets us observe whether the CLI read stdin.
        use std::io::Seek;
        for args in [
            &["write", "demo", "--overwrite", "--no-check"][..],
            &["edit", "demo", "--file", "-"],
        ] {
            let mut input = fs::File::open(&file).unwrap();
            failure(
                cli(root, args)
                    .stdin(input.try_clone().unwrap())
                    .output()
                    .unwrap(),
                "custom",
            );
            assert_eq!(input.stream_position().unwrap(), 0);
        }
        for (args, hint) in [
            (&["format", "demo"][..], "formatter"),
            (
                &["format", "--file", "plugins/demo", "--check"],
                "formatter",
            ),
            (
                &[
                    "write",
                    "demo",
                    "--file",
                    "missing",
                    "--overwrite",
                    "--no-check",
                ],
                "edit",
            ),
            (&["write", "chosen", "--file", "missing"], "edit"),
            (&["edit", "demo", "--file", "missing"], "edit"),
            (&["test", "demo", "--kind", "unit"], "unit test"),
            (
                &[
                    "test",
                    "--file",
                    "plugins/demo/plugin.kdl",
                    "--kind",
                    "unit",
                ],
                "unit test",
            ),
        ] {
            let out = run(args);
            let err = String::from_utf8_lossy(&out.stderr);
            if matches!(args[0], "edit" | "write") {
                assert!(
                    err.contains("plugin source or plugin.kdl")
                        && err.contains("yinz plugins check --file ./plugin.kdl"),
                    "{err}"
                );
            }
            assert!(
                !out.status.success()
                    && err.contains("custom")
                    && err.contains(hint)
                    && err.contains("plugins check"),
                "{args:?}: {err}"
            );
        }
        assert_eq!(
            fs::read_to_string(root.join("plugins/demo.scm")).unwrap(),
            "(define value 1)\n"
        );
        assert!(!root.join("plugins/demo.bak.scm").exists());
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "runner \"custom\"\nentrypoint \"absent\""
        );
        for (path, reason, details) in [
            ("absent", "No such file", "errno Some(2)"),
            ("entry/missing", "Not a directory", "OriginalError"),
            ("dir", "not a regular file", "NativePathMetadata"),
        ] {
            fs::create_dir_all(folder.join("dir")).unwrap();
            fs::write(&file, format!("runner \"custom\"\nentrypoint \"{path}\"")).unwrap();
            for json in [false, true] {
                let out = if json {
                    run(&["check", "demo", "--json"])
                } else {
                    run(&["check", "demo"])
                };
                assert!(!out.status.success());
                let msg = if json {
                    serde_json::from_slice::<Value>(&out.stdout).unwrap()["diagnostics"][0]
                        .as_str()
                        .unwrap()
                        .to_owned()
                } else {
                    String::from_utf8(out.stderr).unwrap()
                };
                for part in [path, reason, details] {
                    assert!(msg.contains(part), "{msg}");
                }
            }
        }
        fs::write(&file, original).unwrap();
        fs::create_dir(root.join("demo")).unwrap();
        fs::write(root.join("demo/plugin.kdl"), "invalid").unwrap();
        for name in ["file:demo", "file:demo/plugin.kdl"] {
            failure(run(&["check", name]), "unknown manifest field");
        }
        assert!(!root.join("started").exists());
        output_text(run(&["format", "demo.scm"]));
        output_text(run(&["format", "demo.scm", "--check"]));
        fs::write(
            root.join("plugins/demo.test.scm"),
            "(test \"ok\" (lambda () (assert #t)))",
        )
        .unwrap();
        let builtin = root.join("yinz/plugins/builtins");
        fs::create_dir_all(&builtin).unwrap();
        fs::create_dir(root.join("plugins/agent-opencode")).unwrap();
        fs::copy(&file, root.join("plugins/agent-opencode/plugin.kdl")).unwrap();
        fs::write(builtin.join("agent-opencode.scm"), "; builtin").unwrap();
        fs::copy(
            root.join("plugins/demo.test.scm"),
            builtin.join("agent-opencode.test.scm"),
        )
        .unwrap();
        for name in ["demo", "demo.scm", "agent-opencode"] {
            assert_eq!(
                success(run(&["test", name, "--kind", "unit", "--json"]))["tests"][0]["status"],
                "passed"
            );
        }
    }

    #[test]
    fn manifest_cli_unit_prefers_managed_targets_over_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), &root.join("yinz"))
            .unwrap();
        let plugins = root.join("plugins");
        fs::create_dir_all(plugins.join("demo")).unwrap();
        fs::write(
            plugins.join("demo/smoke.integration.test.scm"),
            r#"(test "local manifest" (lambda () (assert #t)))"#,
        )
        .unwrap();
        // Both names alias the same manifest, including its own managed name.
        fs::write(
            root.join("config.kdl"),
            format!(
                r#"user_plugin_dir "{0}"
plugins {{
  chosen location="file:{0}/demo"
  demo location="file:{0}/demo"
}}"#,
                plugins.canonicalize().unwrap().display()
            ),
        )
        .unwrap();
        yinz_test_support::write_warm_script(&plugins.join("demo/entry"), "exit 1");
        fs::write(
            plugins.join("demo/plugin.kdl"),
            "runner \"exec\"\ncommand \"./entry\"\n",
        )
        .unwrap();
        let run = |name: &str, kind: &str| {
            cli(root, &["test", name, "--kind", kind, "--json"])
                .output()
                .unwrap()
        };
        failure(
            run("chosen", "unit"),
            "yinz plugins check --file ./plugin.kdl",
        );
        fs::write(plugins.join("chosen.scm"), "; Steel").unwrap();
        fs::write(
            plugins.join("chosen.test.scm"),
            r#"(test "local Steel" (lambda () (assert #t)))"#,
        )
        .unwrap();
        for kind in ["unit", "all"] {
            assert_eq!(
                success(run("chosen", kind))["tests"][0]["name"],
                "local Steel"
            );
        }
        assert_eq!(
            success(run("demo", "all"))["tests"][0]["name"],
            "local manifest"
        );
        let out = run("demo", "unit");
        assert!(!out.status.success());
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        let test = &report["tests"][0];
        assert_eq!(test["status"], "failed");
        let error = test["error"].as_str().unwrap();
        for hint in [
            "Steel-only",
            "native unit test",
            "yinz_plugin_sdk::testing::Harness",
        ] {
            assert!(error.contains(hint), "{error}");
        }
    }

    #[test]
    fn manifest_cli_unit_with_linked_root() {
        let dir = fixture();
        let root = dir.path();
        fs::rename(root.join("plugins"), root.join("sources")).unwrap();
        std::os::unix::fs::symlink("sources", root.join("plugins")).unwrap();
        fs::create_dir(root.join("sources/folder")).unwrap();
        for name in ["folder/foo", "folder/foo.scm"] {
            exercise_scheme_destination(root, name, &root.join("sources/folder/foo.scm"));
        }
        fs::write(root.join("sources/plain.scm"), "(define value 1)").unwrap();
        fs::write(
            root.join("sources/plain.test.scm"),
            r#"(test "linked" (lambda () (assert #t)))"#,
        )
        .unwrap();
        let unit = |name: &str| {
            cli(root, &["test", name, "--kind", "unit", "--json"])
                .output()
                .unwrap()
        };
        assert_eq!(success(unit("plain"))["tests"][0]["status"], "passed");
        failure(unit("demo"), "custom");
        std::os::unix::fs::symlink("plain.scm", root.join("sources/linked-leaf.scm")).unwrap();
        failure(unit("linked-leaf"), "test selection refuses symlinks");
    }

    #[test]
    fn manifest_cli_help_and_static_build() {
        let dir = fixture();
        let root = dir.path();
        let run = |args: &[&str]| cli(root, args).output().unwrap();
        let help = output_text(run(&["check", "--help"]));
        for part in ["plugin.kdl", "--handshake", "Describe", "Load"] {
            assert!(help.contains(part), "{help}");
        }
        for (section, part) in [
            ("guide", "--handshake"),
            ("repositories", "installed pinned selection"),
            ("testing", "takes precedence over implicit"),
            ("protocol", "permission-free `Syntax`"),
        ] {
            let doc = success(run(&["docs", section]));
            assert!(doc["content"].as_str().unwrap().contains(part));
        }
        let folder = root.join("plugins/demo");
        yinz_test_support::write_warm_script(&folder.join("build"), "touch built");
        fs::write(
            folder.join("plugin.kdl"),
            r#"runner "custom"
entrypoint "pending"
build "./build""#,
        )
        .unwrap();
        let r = success(run(&["check", "demo", "--json"]));
        assert_eq!(r["warnings"].as_array().unwrap().len(), 1);
        let out = run(&["check", "demo", "--json", "--handshake"]);
        assert!(!out.status.success());
        let r: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(r["diagnostics"].to_string().contains("build"));
        assert!(!folder.join("built").exists() && !root.join("started").exists());
        failure(run(&["check", "demo.scm", "--handshake"]), "plugin.kdl");
        fs::write(folder.join("plugin.kdl"), "invalid").unwrap();
        failure(
            run(&[
                "write",
                "demo",
                "--no-check",
                "--overwrite",
                "--file",
                "absent",
            ]),
            "plugin.kdl",
        );
    }

    #[test]
    fn manifest_cli_offline_pin() {
        use sha2::{Digest, Sha256};
        let dir = fixture();
        let root = dir.path();
        let key = Sha256::digest(b"https://example.invalid/demo.git\0None");
        let repo = root.join("yinz/plugin-repositories").join(
            key.iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        );
        let revision = format!("revisions/{}", "a".repeat(40));
        let checkout = repo.join(&revision);
        fs::create_dir_all(checkout.join("demo")).unwrap();
        std::os::unix::fs::symlink(&revision, repo.join("current")).unwrap();
        fs::write(checkout.join("entry"), "").unwrap();
        fs::write(
            checkout.join("demo/plugin.kdl"),
            "runner \"custom\"\nentrypoint \"../entry\"",
        )
        .unwrap();
        let run = || cli(root, &["check", "pinned", "--json"]).output().unwrap();
        assert_eq!(success(run())["diagnostics"], json!([]));
        assert!(!root.join("started").exists());
        for args in [
            &["format", "pinned"][..],
            &["write", "pinned", "--file", "missing"],
            &["edit", "pinned", "--file", "missing"],
            &["test", "pinned", "--kind", "unit"],
        ] {
            let out = cli(root, args).output().unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                err.contains(r#"yinz plugins check "pinned""#)
                    && err.contains("same configuration")
                    && err.contains("local development checkout")
                    && !err.contains("--file"),
                "{err}"
            );
            if matches!(args[0], "write" | "edit") {
                assert!(err.contains("plugin source or plugin.kdl"), "{err}");
            }
            failure(out, "custom");
        }
        success(
            cli(root, &["check", "pinned", "--handshake", "--json"])
                .output()
                .unwrap(),
        );
        let record = observed(&checkout.join("demo"));
        assert_eq!(
            record["location"],
            json!({"Git": {
                "repo": "https://example.invalid/demo.git",
                "entrypoint": "demo/plugin.kdl",
                "revision": null,
            }})
        );
        assert_eq!(record["config"]["hide"], "yes");
        fs::remove_file(checkout.join("entry")).unwrap();
        let out = run();
        assert!(!out.status.success());
        assert!(
            serde_json::from_slice::<Value>(&out.stdout).unwrap()["diagnostics"][0]
                .as_str()
                .unwrap()
                .contains("../entry")
        );
    }

    fn observed(folder: &Path) -> Value {
        let record: Value =
            serde_json::from_slice(&fs::read(folder.join("observed.json")).unwrap()).unwrap();
        assert_eq!(record["ops"], json!(["Hello", "Initialize", "Describe"]));
        assert!(!folder.join("unexpected-call").exists());
        let pid = Pid::from_raw(record["pid"].as_i64().unwrap() as i32);
        assert_eq!(killpg(pid, None), Err(nix::errno::Errno::ESRCH));
        record
    }

    #[test]
    fn manifest_cli_provider_file_limit_before_handshake() {
        let dir = fixture();
        let root = dir.path();
        let folder = root.join("plugins/demo");
        fs::write(
            folder.join("plugin.kdl"),
            "runner \"custom\"\nentrypoint \"entry\"\nagent-provider \"provider.json\"",
        )
        .unwrap();
        let probe = || {
            cli(root, &["check", "demo", "--handshake", "--json"])
                .output()
                .unwrap()
        };
        let mut json = br#"{"kind":"demo","executable":"test"}"#.to_vec();
        json.resize(65_537, b' ');
        fs::write(folder.join("provider.json"), &json).unwrap();
        let out = probe();
        assert!(!out.status.success());
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        let error = report["diagnostics"][0].as_str().unwrap();
        assert!(
            error.contains("provider.json") && error.contains("exceeds 65536 bytes"),
            "{error}"
        );
        assert!(!root.join("started").exists());

        fs::write(folder.join("provider.json"), &json[..65_536]).unwrap();
        success(cli(root, &["check", "demo", "--json"]).output().unwrap());
        assert!(!root.join("started").exists());
        success(probe());
        assert!(root.join("started").exists());
        observed(&folder);
    }

    #[test]
    fn manifest_cli_handshake() {
        let dir = fixture();
        let root = dir.path();
        let folder = root.join("plugins/demo").canonicalize().unwrap();
        let run = |name: &str| {
            cli(root, &["check", name, "--handshake", "--json"])
                .output()
                .unwrap()
        };
        let report = success(run("chosen"));
        assert!(root.join("started").exists());
        let text = report["outline"][0]["text"].as_str().unwrap();
        for part in [
            "protocol v1",
            "script",
            "version",
            "2",
            "capabilities",
            "render",
            "workers",
        ] {
            assert!(text.contains(part), "{text}");
        }
        let record = observed(&folder);
        assert_eq!(record["config"]["hide"], "yes");
        assert_eq!(record["env"], "yes");
        assert_eq!(
            record["argv"],
            json!(["probe-ok", "two words", folder.join("entry")])
        );
        assert_eq!(record["runner"], "custom");
        let location = json!({"File": folder.join("plugin.kdl")});
        assert_eq!(record["location"], location);
        fs::remove_file(folder.join("observed.json")).unwrap();
        success(run("fallback"));
        let fallback = observed(&folder);
        assert_eq!(fallback["location"], location);
        assert_eq!(fallback["config"]["hide"], "yes");
        fs::write(
            folder.join("plugin.kdl"),
            "runner \"custom\"\nentrypoint \"entry\"",
        )
        .unwrap();
        for name in ["file:demo", "file:demo/plugin.kdl"] {
            fs::remove_file(root.join("started")).unwrap();
            fs::remove_file(folder.join("observed.json")).unwrap();
            success(run(name));
            assert!(root.join("started").exists(), "{name}");
            let direct = observed(&folder);
            assert_eq!(direct["location"], location);
            assert_eq!(direct["config"], json!({}));
        }
        let peer = std::env::var("YINZ_TEST_V1_RUNNER").unwrap();
        for (mode, reason) in [
            ("ok", ""),
            ("exit", "Ready"),
            ("unsupported", "Describe"),
            ("disagree", "workers"),
        ] {
            let extra = if mode == "disagree" {
                "\npane\nworkers \"a\""
            } else {
                ""
            };
            fs::write(
                folder.join("plugin.kdl"),
                format!("runner \"exec\"\ncommand \"peer\" \"probe-{mode}\" \"$literal\"{extra}"),
            )
            .unwrap();
            let mut cmd = cli(root, &["check", "demo", "--handshake", "--json"]);
            let bin = std::path::PathBuf::from(&peer);
            let path = std::env::join_paths([folder.as_path(), Path::new("/usr/bin")]).unwrap();
            if mode == "ok" {
                std::os::unix::fs::symlink(bin, folder.join("peer")).unwrap();
            }
            let out = cmd.env("PATH", path).output().unwrap();
            if reason.is_empty() {
                success(out);
                assert_eq!(observed(&folder)["argv"], json!(["probe-ok", "$literal"]));
            } else {
                assert!(!out.status.success());
                let r: Value = serde_json::from_slice(&out.stdout).unwrap();
                let msg = r["diagnostics"].to_string();
                assert!(msg.contains(reason), "{msg}");
                if mode == "disagree" {
                    assert!(msg.contains("render") && msg.contains("disagrees"), "{msg}");
                    assert!(r["outline"][0]["text"].as_str().unwrap().contains("script"));
                }
            }
        }
    }

    #[test]
    fn manifest_cli_interrupt_after_ready() {
        let dir = fixture();
        let root = dir.path();
        let folder = root.join("plugins/demo");
        let peer = std::env::var("YINZ_TEST_V1_RUNNER").unwrap();
        fs::write(
            root.join("config.kdl"),
            format!("plugin_runners {{ custom \"{peer}\" \"probe-stall\"; }}"),
        )
        .unwrap();
        let child = cli(
            root,
            &["check", "--file", "plugins/demo", "--handshake", "--json"],
        )
        .spawn()
        .unwrap();
        let seen = yinz_test_support::Watched::new(false);
        std::thread::scope(|scope| {
            let trace = folder.join("observed.json");
            let state = seen.clone();
            scope.spawn(move || {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(12);
                while !trace.exists() && std::time::Instant::now() < deadline {
                    std::thread::yield_now();
                }
                *state.lock() = trace.exists();
            });
            seen.wait_until("Describe", std::time::Duration::from_secs(15), |v| {
                v.then_some(())
            });
        });
        kill(Pid::from_raw(child.id() as i32), Signal::SIGINT).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(!out.status.success());
        let r: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(r["diagnostics"].to_string().contains("cancel"), "{r}");
        observed(&folder);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn plugin_runner_status_manifest_history_and_recovery() {
    let session = Session::with_setup(|dir| {
        let peer = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
        for name in ["tools", "other"] {
            let root = dir.join(name);
            std::fs::create_dir(&root).unwrap();
            std::fs::write(root.join("entry.data"), "logs").unwrap();
            std::fs::write(
                root.join("plugin.kdl"),
                "runner \"example\"\nentrypoint \"entry.data\"\n",
            )
            .unwrap();
        }
        std::fs::write(
            dir.join("config.kdl"),
            format!(
                r#"
load_plugins clear-defaults=true {{}}
detachable_panes false
plugin_runners {{ example {peer:?} "manifest-local" "fixture"; }}
plugins {{ my-tools location="{}"; }}
"#,
                url::Url::from_file_path(dir.join("tools")).unwrap()
            ),
        )
        .unwrap();
    });
    let log = |target: &str| success(session.run(&["plugins", "log", target, "--json"], None));
    let wait = |target: &str, state: &str, needle: &str| {
        let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
        loop {
            let current = log(target);
            if current["plugins"][0]["state"] == state
                && current["output"].as_str().unwrap().contains(needle)
            {
                break current;
            }
            assert!(std::time::Instant::now() < deadline, "{current}");
        }
    };
    let start = |target| {
        success(session.run(&["plugins", "start", target, "--json"], None))["plugins"][0]["id"]
            .clone()
    };
    let tools = start("my-tools");
    let other = start("./other");
    assert_ne!(tools, other);
    wait("my-tools", "running", "stderr-tools");
    wait("./other", "running", "stderr-other");
    let details = "runner: script version: 2 protocol: 1";
    let list = session.plugin_cli(&["plugins", "list", "--running"]);
    assert_eq!(list.matches(details).count(), 2, "{list}");
    let root = session.0.path().canonicalize().unwrap();
    for (name, excluded, id, targets) in [
        (
            "tools",
            "other",
            &tools,
            &["./tools", "./tools/plugin.kdl", "file:tools", "my-tools"][..],
        ),
        ("other", "tools", &other, &["./other"][..]),
    ] {
        let tag = format!("[example:{}]", root.join(name).join("entry.data").display());
        for target in targets {
            let current = log(target);
            let plugin = &current["plugins"][0];
            assert_eq!(&plugin["id"], id, "{current}");
            assert_eq!(plugin["state"], "running");
            assert_eq!(plugin["runner_name"], "script");
            assert_eq!(plugin["runner_version"], "2");
            assert_eq!(plugin["protocol_version"], 1);
            assert_eq!(current["historical"], true);
            assert!(current["runtime"].as_str().unwrap().contains(details));
            let plain = session.plugin_cli(&["plugins", "log", target]);
            assert!(
                plain.starts_with(&format!("plugin_{id}: running")) && plain.contains(details),
                "{plain}"
            );
            for text in [plain.as_str(), current["output"].as_str().unwrap()] {
                for prefix in ["output", "second", "diagnostic", "stderr"] {
                    let token = format!("{prefix}-{name}");
                    assert!(
                        text.lines()
                            .any(|line| line.contains(&tag) && line.contains(&token)),
                        "{text}"
                    );
                    assert!(!text.contains(&format!("{prefix}-{excluded}")), "{text}");
                }
            }
        }
    }
    let reload = |mode| {
        std::fs::write(root.join("tools/entry.data"), mode).unwrap();
        session.plugin_cli(&["plugins", "reload", "./tools/plugin.kdl"]);
    };
    for (mode, needle, suffix) in [
        (
            "reject",
            "runner script 2 selected protocol 42",
            "READY_STDERR_SUFFIX",
        ),
        ("exit", "exit status: 26", "INITIALIZE_EXIT_SUFFIX"),
    ] {
        reload(mode);
        let current = wait("my-tools", "failed", needle);
        let plugin = &current["plugins"][0];
        assert_eq!(plugin["id"], tools);
        for field in ["runner_name", "runner_version", "protocol_version"] {
            assert!(plugin.get(field).is_none(), "{current}");
        }
        for text in [
            plugin["latest_error"].as_str().unwrap(),
            current["output"].as_str().unwrap(),
        ] {
            assert!(
                text.contains("example") && text.contains(needle) && text.contains(suffix),
                "{text}"
            );
            if mode == "reject" {
                assert!(text.contains("offers protocol [1]"), "{text}");
            }
        }
        assert!(!log("./other")["output"].as_str().unwrap().contains(suffix));
        reload("logs");
        let recovered = wait("file:tools", "running", "output-tools");
        assert_eq!(recovered["plugins"][0]["id"], tools);
        assert_eq!(recovered["plugins"][0]["runner_name"], "script");
        assert!(recovered["plugins"][0]["latest_error"].is_null());
    }
}

#[test]
fn plugin_status_session_discovery() {
    let root = tempfile::tempdir().unwrap();
    let socket_file = root.path().join("socket-file");
    std::fs::write(&socket_file, "").unwrap();
    let status = |target: &str| {
        command(root.path())
            .env("YINZ_SOCKET_DIR", &socket_file)
            .args(["plugins", "status", target])
            .output()
            .unwrap()
    };
    let declared = output_text(status("strider"));
    for text in [
        "yinz:strider declared runner: steel (runtime status unknown:",
        socket_file.to_str().unwrap(),
        "check YINZ_SOCKET_DIR",
    ] {
        assert!(declared.contains(text), "{declared}");
    }
    failure(status("plugin_42"), "check YINZ_SOCKET_DIR");

    let session = Session::start(
        |dir| {
            std::fs::write(
                dir.join("config.kdl"),
                "load_plugins clear-defaults=true {}",
            )
            .unwrap()
        },
        false,
    );
    let mut second = command(session.0.path());
    second.args([
        "--config",
        "config.kdl",
        "attach",
        "--create-background",
        "another-session",
    ]);
    output_text(second.output().unwrap());
    let root = session.0.path();
    let paths = yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs {
        socket_dir: Some(root.to_path_buf()),
        ..yinz_runtime::PathInputs::for_root(root)
    })
    .unwrap();
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    let ready = loop {
        if yinz_session::sessions::get_sessions(&paths).is_ok_and(|sessions| {
            ["portable-test", "another-session"].iter().all(|name| {
                sessions
                    .iter()
                    .any(|(session, _)| session.as_str() == *name)
            })
        }) {
            break true;
        }
        if std::time::Instant::now() >= deadline {
            break false;
        }
    };
    let status = |target: &str| {
        command(session.0.path())
            .args(["--config", "config.kdl", "plugins", "status", target])
            .output()
            .unwrap()
    };
    let statuses = ready.then(|| (status("strider"), status("plugin_42")));
    output_text(
        command(session.0.path())
            .args(["kill-session", "another-session"])
            .output()
            .unwrap(),
    );
    let (builtin, id) = statuses.expect("both sessions must answer discovery before Status");
    let reason = "multiple sessions available; pass --session NAME";
    assert_eq!(
        output_text(builtin).trim(),
        format!("yinz:strider declared runner: steel (runtime status unknown: {reason})")
    );
    failure(id, reason);
}

#[test]
fn plugin_status_pins_session_and_transport_failure() {
    use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
    use std::{os::fd::AsFd, os::unix::net::UnixListener};
    use yinz_ipc::ipc::{ClientToServerMsg, IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::cli::{PluginOperation, PluginResponse};

    let root = tempfile::tempdir().unwrap();
    let sockets = root
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    std::fs::create_dir(&sockets).unwrap();
    let listener = UnixListener::bind(sockets.join("selected")).unwrap();
    let mut child = command(root.path())
        .args([
            "plugins",
            "status",
            "strider",
            "repl",
            "strider",
            "plugin_42",
        ])
        .spawn()
        .unwrap();
    let timeout = yinz_test_support::default_timeout();
    let accept = || -> anyhow::Result<_> {
        let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
        anyhow::ensure!(
            poll(&mut fds, PollTimeout::try_from(timeout)?)? > 0,
            "Status did not connect"
        );
        let (peer, _) = listener.accept()?;
        let sender = IpcSenderWithContext::<ServerToClientMsg>::new(
            interprocess::os::unix::uds_local_socket::Stream::from(peer).into(),
        );
        sender.set_send_timeout(Some(timeout))?;
        let mut receiver = sender.get_receiver::<ClientToServerMsg>()?;
        receiver.set_recv_timeout(Some(timeout))?;
        let message = receiver
            .recv_client_msg()
            .msg()
            .map(|(message, _)| message)
            .ok_or_else(|| anyhow::anyhow!("no request from Status"))?;
        Ok((sender, receiver, message))
    };
    let exchange = (|| -> anyhow::Result<()> {
        let (mut sender, _, message) = accept()?;
        anyhow::ensure!(
            matches!(message, ClientToServerMsg::ConnStatus),
            "{message:?}"
        );
        sender.send_server_msg(ServerToClientMsg::Connected {
            native_render_revision: None,
            warp_companions: false,
            warp_held_terminals: false,
            warp_agent_tracking: false,
            warp_pane_metadata: false,
            warp_terminal_state: 0,
            signal_quit: false,
            update_protocol: 0,
            server_version: String::new(),
            server_host: String::new(),
        })?;

        let (mut sender, mut receiver, message) = accept()?;
        let ClientToServerMsg::PluginRequest {
            request_id,
            request,
        } = message
        else {
            anyhow::bail!("expected first Inspect, got {message:?}");
        };
        anyhow::ensure!(
            request.operation == PluginOperation::Inspect
                && request.target.as_deref() == Some("strider"),
            "unexpected first request: {request:?}"
        );
        sender.send_server_msg(ServerToClientMsg::PluginResponse {
            request_id,
            result: Ok(PluginResponse { plugins: vec![] }),
        })?;
        anyhow::ensure!(
            receiver
                .recv_client_msg()
                .msg()
                .is_some_and(|(message, _)| matches!(message, ClientToServerMsg::ClientExited)),
            "Status did not close its first Inspect"
        );

        let (_, _, message) = accept()?;
        let ClientToServerMsg::PluginRequest { request, .. } = message else {
            anyhow::bail!("expected second Inspect without rediscovery, got {message:?}");
        };
        anyhow::ensure!(
            request.operation == PluginOperation::Inspect
                && request.target.as_deref() == Some("repl"),
            "unexpected second request: {request:?}"
        );
        // The second connection closed without a reply. Keep listening to detect a retry.
        let mut fds = [
            PollFd::new(listener.as_fd(), PollFlags::POLLIN),
            PollFd::new(child.stderr.as_ref().unwrap().as_fd(), PollFlags::POLLIN),
        ];
        anyhow::ensure!(
            poll(&mut fds, PollTimeout::try_from(timeout)?)? > 0
                && fds[0].revents() == Some(PollFlags::empty()),
            "Status retried the failed session or did not finish"
        );
        Ok(())
    })();
    if exchange.is_err() {
        let _ = child.kill();
    }
    let output = child.wait_with_output().unwrap();
    exchange.unwrap();
    assert!(!output.status.success(), "{output:?}");
    let rows = String::from_utf8(output.stdout).unwrap();
    let rows: Vec<_> = rows.lines().collect();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[0], "yinz:strider declared runner: steel (not loaded)");
    assert!(
        rows[1].starts_with(
            "yinz:repl declared runner: repl (runtime status unknown: session disconnected"
        ),
        "{rows:?}"
    );
    assert_eq!(
        rows[2],
        "yinz:strider declared runner: steel (runtime status unknown)"
    );
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("plugin_42: runtime status unknown: session disconnected"),
        "{error}"
    );
}

#[test]
fn plugin_status_interrupts_inspect() {
    use nix::{
        poll::{poll, PollFd, PollFlags, PollTimeout},
        sys::signal::{kill, Signal},
        unistd::Pid,
    };
    use std::{
        io,
        os::{
            fd::AsFd,
            unix::{net::UnixListener, process::ExitStatusExt},
        },
        time::Duration,
    };

    let root = tempfile::tempdir().unwrap();
    let sockets = root
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    std::fs::create_dir(&sockets).unwrap();
    let listener = UnixListener::bind(sockets.join("blocked")).unwrap();
    let timeout = Duration::from_secs(10);
    for signal in [Signal::SIGINT, Signal::SIGTERM] {
        let mut child = command(root.path())
            .args([
                "--session",
                "blocked",
                "plugins",
                "status",
                "strider",
                "repl",
            ])
            .spawn()
            .unwrap();
        let result = (|| -> io::Result<()> {
            let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
            if poll(&mut fds, PollTimeout::try_from(timeout).unwrap())? == 0 {
                return Err(io::Error::other("Status did not connect"));
            }
            let (mut peer, _) = listener.accept()?;
            peer.set_read_timeout(Some(timeout))?;
            // Wait for the request and hold its reply while interrupting Status.
            peer.read_exact(&mut [0])?;
            kill(Pid::from_raw(child.id() as i32), signal)?;
            io::copy(&mut peer, &mut io::sink())?;
            Ok(())
        })();
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait().unwrap();
        result.expect("Status must close the Inspect connection when interrupted");
        assert_eq!(status.signal(), Some(signal as i32));
    }
}

#[cfg(all(
    feature = "builtin-sdk-fixture",
    any(target_os = "linux", target_os = "macos")
))]
#[test]
fn builtin_sdk_integration_driver() {
    use std::{fs, os::unix::fs::symlink};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let data = root.join("yinz");
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), &data).unwrap();
    let installed = data.join("plugins/builtins");
    let driver = installed.join("test-fixture.integration.test.scm");
    let entry = installed.join("test-fixture.scm");
    assert!(!entry.exists() && !driver.exists());
    let managed = root.join("managed");
    fs::create_dir(&managed).unwrap();
    fs::write(
        root.join("config.kdl"),
        format!("user_plugin_dir {managed:?}\nplugins {{ sdk location=\"yinz:test-fixture\"; }}\n"),
    )
    .unwrap();
    let run = |name: &str, kind: &str| {
        command(&root)
            .env_remove("YINZ_COMPILATION_WORKER")
            .env_remove("YINZ_TEST_WORKER_GENERATION")
            .args([
                "--config",
                "config.kdl",
                "plugins",
                "test",
                name,
                "--kind",
                kind,
                "--json",
            ])
            .output()
            .unwrap()
    };
    let fixture =
        include_str!("../../yinz-steel-builtins/fixtures/test-fixture.integration.test.scm");
    fs::write(&driver, fixture).unwrap();
    for kind in ["integration", "all"] {
        let report = success(run("test-fixture", kind));
        let tests = report["tests"].as_array().unwrap();
        assert_eq!(tests.len(), 1, "{report}");
        assert_eq!(
            tests[0]["name"],
            "SDK fixture renders its configured label and size"
        );
        assert_eq!(tests[0]["status"], "passed");
    }
    failure(
        run("test-fixture", "unit"),
        "SDK builtin has no Scheme source",
    );
    failure(
        run("sdk", "integration"),
        "SDK builtin has no Scheme source",
    );

    fs::remove_file(&driver).unwrap();
    fs::write(entry, "(error \"stale entry\")").unwrap();
    fs::write(
        installed.join("test-fixture.test.scm"),
        "(error \"stale unit\")",
    )
    .unwrap();
    fs::write(managed.join("test-fixture.scm"), "").unwrap();
    let namesake = managed.join("test-fixture.integration.test.scm");
    fs::write(&namesake, fixture).unwrap();
    for kind in ["integration", "all"] {
        failure(
            run("test-fixture", kind),
            "test-fixture.integration.test.scm",
        );
    }
    symlink(&namesake, &driver).unwrap();
    failure(run("test-fixture", "integration"), "without symlinks");
    fs::remove_file(&driver).unwrap();
    fs::create_dir(&driver).unwrap();
    failure(run("test-fixture", "all"), "regular SDK integration driver");
}

#[cfg(feature = "builtin-sdk-fixture")]
#[test]
fn builtin_sdk_inspection_offline() {
    use std::{fs, io::Seek};
    use yinz_server::plugin_authoring::LogIdentity;
    use yinz_types::input::layout::RunPluginLocation;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let managed = root.join("managed");
    let source = managed.join("test-fixture.scm");
    let nested = managed.join("nested/test-fixture.scm");
    let install = root.join("yinz/plugins/builtins");
    let stale = install.join("test-fixture.scm");
    let scheme = "(define value 1)\n";
    let config = root.join("config.kdl");
    let aliases = format!(
        "user_plugin_dir {managed:?}\nplugins {{ sdk location=\"yinz:%74est-fixture\"; scheme location=\"file:{0}\"; }}\n",
        source.display(),
    );
    fs::write(&config, &aliases).unwrap();
    let cli = |args: &[&str]| {
        let mut cmd = command(&root);
        cmd.args(["--config", "config.kdl", "plugins"]).args(args);
        cmd
    };
    let run = |args: &[&str]| cli(args).output().unwrap();
    let source_free = success(run(&["check", "test-fixture", "--json"]));
    assert_eq!(source_free["builtin"]["location"], "yinz:test-fixture");
    assert_eq!(source_free["diagnostics"], json!([]));
    for path in [
        &source,
        &nested,
        &stale,
        &install.join("test-fixture-unknown.scm"),
        &install.join("strider.scm"),
    ] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, scheme).unwrap();
    }
    let list = success(run(&["list"]));
    assert_eq!(list["directory"], json!(managed));
    assert_eq!(list["files"], json!([nested, source]));
    assert_eq!(list["manifests"], json!([]));
    for (tag, runner_kind) in [
        ("test-fixture", "sdk"),
        ("test-fixture-unknown", "sdk"),
        ("strider", "steel"),
        ("repl", "repl"),
    ] {
        assert!(list["builtins"].as_array().unwrap().contains(&json!({
            "location": format!("yinz:{tag}"),
            "runner_kind": runner_kind,
        })));
    }
    for name in ["test-fixture", "sdk", "yinz:%74est-fixture"] {
        let report = success(run(&["check", name, "--json"]));
        assert_eq!(
            report["builtin"],
            json!({"location":"yinz:test-fixture","runner_kind":"sdk"})
        );
        assert_eq!(report["pane"], "yes");
        assert_eq!(report["diagnostics"], json!([]));
        let text = output_text(run(&["check", name]));
        assert!(
            text.contains("yinz:test-fixture declared runner: sdk registration verified"),
            "{text}"
        );
        assert!(text.contains("pane: yes"), "{text}");
    }
    for (args, diagnostic) in [
        (
            &["check", "test-fixture-unknown"][..],
            "no SDK runner factory",
        ),
        (&["check", "yinz:absent"], "unknown builtin plugin"),
        (
            &["check", "test-fixture", "--handshake"],
            "--handshake requires a plugin.kdl",
        ),
        (&["check", "plugin_42"], "session instance ID"),
        (
            &["check", "strider"],
            "check the installed source with --file",
        ),
        (&["check", "repl"], "no source check"),
    ] {
        let out = run(&[args, &["--json"]].concat());
        assert!(!out.status.success());
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            report["diagnostics"][0]
                .as_str()
                .unwrap()
                .contains(diagnostic),
            "{report}"
        );
    }
    let installed = install.join("strider.scm");
    success(run(&[
        "check",
        "--file",
        installed.to_str().unwrap(),
        "--json",
    ]));
    for (out, reason) in [
        (run(&["status", "sdk"]), "no available session"),
        (
            cli(&["status", "sdk"])
                .env("YINZ_PANE_REF", "unavailable")
                .output()
                .unwrap(),
            "invalid YINZ_PANE_REF",
        ),
    ] {
        let unavailable = output_text(out);
        assert_eq!(
            unavailable.trim(),
            format!("yinz:test-fixture declared runner: sdk (runtime status unknown: {reason})"),
        );
    }
    failure(run(&["status", "yinz:absent"]), "unknown local builtin");

    for args in [
        &["write", "test-fixture", "--overwrite", "--no-check"][..],
        &["edit", "sdk", "--file", "-"],
    ] {
        let mut input = fs::File::open(&source).unwrap();
        failure(
            cli(args)
                .stdin(input.try_clone().unwrap())
                .output()
                .unwrap(),
            "SDK builtin has no Scheme source",
        );
        assert_eq!(input.stream_position().unwrap(), 0);
    }
    failure(
        run(&["format", "yinz:%74est-fixture"]),
        "SDK builtin has no Scheme source",
    );
    failure(
        run(&["test", "test-fixture", "--kind", "unit"]),
        "SDK builtin has no Scheme source",
    );
    assert_eq!(fs::read_to_string(&source).unwrap(), scheme);
    assert_eq!(fs::read_to_string(&stale).unwrap(), scheme);
    assert_eq!(fs::read_dir(&managed).unwrap().count(), 2);
    success(run(&["check", "test-fixture.scm", "--json"]));
    let source_name = source.to_str().unwrap();
    output_text(run(&["format", "--file", source_name, "--check"]));

    let file_marker =
        |path: &Path| LogIdentity::new(&RunPluginLocation::File(path.into()), path, &root).marker();
    let builtin = LogIdentity::new(
        &RunPluginLocation::Yinz(yinz_types::data::PluginTag::new("test-fixture")),
        &source,
        &root,
    )
    .marker();
    let builtin_line = format!("{builtin} builtin history\n");
    let file_line = format!("{} managed history\n", file_marker(&source));
    let nested_line = format!("{} nested history\n", file_marker(&nested));
    let unrelated = file_marker(&root.join("elsewhere/test-fixture.scm"));
    let log_dir = root.join(format!("yinz-{}/yinz-log", nix::unistd::Uid::current()));
    fs::create_dir_all(&log_dir).unwrap();
    fs::write(log_dir.join("yinz.log"), format!(
        "old test-fixture.scm\n{builtin_line}{file_line}{nested_line}{unrelated} unrelated history\n"
    )).unwrap();
    for (target, expected) in [
        ("test-fixture", &builtin_line),
        ("sdk", &builtin_line),
        ("yinz:%74est-fixture", &builtin_line),
        ("test-fixture.scm", &file_line),
        ("nested/test-fixture.scm", &nested_line),
        (source_name, &file_line),
        ("scheme", &file_line),
    ] {
        let log = success(run(&["log", target, "--json"]));
        assert_eq!(log["output"], *expected, "{target}");
    }

    fs::write(
        &config,
        aliases.replace("scheme location", "test-fixture location"),
    )
    .unwrap();
    let check = success(run(&["check", "test-fixture", "--json"]));
    assert!(check.get("builtin").is_none());
    assert_eq!(
        success(run(&["log", "test-fixture", "--json"]))["output"],
        file_line
    );
    assert_eq!(
        success(run(&["log", "yinz:test-fixture", "--json"]))["output"],
        builtin_line
    );
    assert_eq!(
        success(run(&["check", "yinz:test-fixture", "--json"]))["builtin"]["runner_kind"],
        "sdk"
    );
}

#[cfg(all(
    feature = "builtin-sdk-fixture",
    any(target_os = "linux", target_os = "macos")
))]
#[test]
fn builtin_sdk_inspection_lifecycle() {
    use std::{fs, time::Instant};
    use yinz_server::plugin_authoring::LogIdentity;
    use yinz_types::input::layout::RunPluginLocation;

    const TAG: &str = "test-fixture";
    const URL: &str = "yinz:test-fixture";
    const ENCODED: &str = "yinz:%74est-fixture";
    const ALIAS: &str = "sdk-pane";
    const RUNNER: &str = "yinz-plugin-sdk";
    let session = Session::start_with_command(
        |dir, start| {
            start
                .env_remove("YINZ_COMPILATION_WORKER")
                .env_remove("YINZ_TEST_WORKER_GENERATION");
            let control = dir.canonicalize().unwrap().join("control");
            fs::write(&control, "first").unwrap();
            fs::write(dir.join("config.kdl"), format!(
                "load_plugins clear-defaults=true {{}}\ndetachable_panes false\nplugins {{ {ALIAS} location=\"{ENCODED}\" {{ test-control {control:?}; label \"one\"; }}; }}\n"
            )).unwrap();
        },
        true,
    );
    let root = session.0.path().canonicalize().unwrap();
    let control = root.join("control");
    assert!(!root.join("yinz/plugins/builtins/test-fixture.scm").exists());
    let log = |target: &str, configuration: Option<&str>| {
        let mut args = vec!["plugins", "log", target, "--lines", "200", "--json"];
        if let Some(configuration) = configuration {
            args.extend(["--configuration-json", configuration]);
        }
        success(session.run(&args, None))
    };
    let status = |target: &str| session.plugin_cli(&["plugins", "status", target]);
    let running = || success(session.run(&["plugins", "list", "--running", "--json"], None));
    let start = |target: &str, configuration: Option<&str>| {
        let mut args = vec!["plugins", "start", target, "--json"];
        if let Some(configuration) = configuration {
            args.extend(["--configuration-json", configuration]);
        }
        let record = success(session.run(&args, None));
        format!("plugin_{}", record["plugins"][0]["id"].as_u64().unwrap())
    };
    let wait_load = |id: &str, token: &str| {
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        let raw_id = id.strip_prefix("plugin_").unwrap();
        let guest = format!("sdk-load {token} {URL} plugin={raw_id} client=");
        loop {
            let record = log(id, None);
            let plugin = &record["plugins"][0];
            let history = record["output"].as_str().unwrap();
            if plugin["state"] == "running"
                && plugin["runner_name"] == RUNNER
                && plugin["protocol_version"] == 1
                && let Some((client, generation)) = history
                    .lines()
                    .find_map(|line| line.split_once(&guest)?.1.trim().split_once(" generation="))
            {
                let host_record =
                    format!("plugin={raw_id} client={client} generation={generation} phase=load");
                if history
                    .lines()
                    .any(|line| line.contains(&host_record) && line.contains("ok=true"))
                {
                    return (plugin.clone(), generation.parse::<u64>().unwrap());
                }
            }
            assert!(
                Instant::now() < deadline,
                "{id} did not finish Load for {token}: {record}"
            );
        }
    };
    assert_eq!(
        status(TAG).trim(),
        format!("{URL} declared runner: sdk (not loaded)")
    );
    let cold = log(TAG, None);
    assert_eq!(cold["runtime"], "not loaded");
    assert_eq!(cold["plugins"], json!([]));
    let steel = status("strider");
    assert!(
        steel.contains("yinz:strider declared runner: steel (not loaded)"),
        "{steel}"
    );

    let first_configuration = json!({"test-control": control,"label":"one"});
    let first_exact = first_configuration.to_string();
    let first = start(TAG, Some(&first_exact));
    let (initial, generation) = wait_load(&first, "first");
    assert_eq!(initial["configuration"], first_configuration);
    assert_eq!(initial["pane"], true);
    let row = status(&first);
    assert!(row.contains(&format!("{first} running {URL}")), "{row}");
    assert!(row.contains(&format!("runner: {RUNNER}")), "{row}");
    assert_eq!(status(ALIAS), row);
    assert_eq!(status(ENCODED), row);

    fs::write(&control, "second").unwrap();
    let second_configuration = json!({"test-control":control,"label":"two"});
    let second_exact = second_configuration.to_string();
    let second = start(ALIAS, Some(&second_exact));
    assert_ne!(first, second);
    let (other, _) = wait_load(&second, "second");
    assert_eq!(other["configuration"], second_configuration);
    for name in [ALIAS, ENCODED] {
        let record = log(name, Some(&first_exact));
        assert_eq!(record["plugins"], json!([initial]));
        assert!(record["output"]
            .as_str()
            .unwrap()
            .contains("sdk-load first"));
    }
    let list = running();
    let plugins = list["plugins"].as_array().unwrap();
    assert!(
        plugins.contains(&initial) && plugins.contains(&other),
        "{list}"
    );
    let repository = root.join("repo");
    fs::create_dir(&repository).unwrap();
    fs::write(repository.join("main.scm"), "(void)").unwrap();
    fs::create_dir(root.join("config.d")).unwrap();
    let alias_config = root.join("config.d/status.kdl");
    fs::write(
        &alias_config,
        format!("plugins {{ {first} repo={repository:?} entrypoint=\"main.scm\"; }}\n"),
    )
    .unwrap();
    let ambiguous = session.run(&["plugins", "status", TAG], None);
    assert!(!ambiguous.status.success());
    let error = String::from_utf8_lossy(&ambiguous.stderr);
    for part in [
        "ambiguous plugin",
        "`plugins log plugin_N` with a matching instance ID in the same session",
        "keep any `--session NAME` before `plugins`",
        &first,
        &second,
        &initial["configuration"].to_string(),
        &other["configuration"].to_string(),
    ] {
        assert!(error.contains(part), "{error}");
    }
    assert!(!error.contains("--configuration-json"), "{error}");
    let shadowed = status(&first);
    assert!(shadowed.starts_with(&format!("{first}:")), "{shadowed}");
    assert!(shadowed.contains("user-managed"), "{shadowed}");
    assert_eq!(log(&first, None)["plugins"], json!([initial]));
    fs::remove_file(alias_config).unwrap();

    fs::write(&control, "reloaded").unwrap();
    success(session.run(&["plugins", "reload", &first, "--json"], None));
    let (reloaded, replacement) = wait_load(&first, "reloaded");
    assert_ne!(replacement, generation);
    for key in [
        "id",
        "location",
        "configuration",
        "pane",
        "background",
        "clients",
        "shared",
    ] {
        assert_eq!(reloaded[key], initial[key], "{key}");
    }
    failure(
        session.run(&["plugins", "stop", TAG], None),
        "--configuration-json",
    );
    assert_eq!(log(TAG, Some(&first_exact))["plugins"], json!([reloaded]));
    assert_eq!(log(TAG, Some(&second_exact))["plugins"], json!([other]));
    success(session.run(
        &[
            "plugins",
            "stop",
            TAG,
            "--configuration-json",
            &first_exact,
            "--json",
        ],
        None,
    ));
    failure(
        session.run(&["plugins", "status", &first], None),
        "not loaded",
    );
    assert_eq!(log(&second, None)["plugins"], json!([other]));
    assert_eq!(log(TAG, Some(&first_exact))["plugins"], json!([]));

    let namesake = root.join("plugins/test-fixture.scm");
    fs::create_dir_all(namesake.parent().unwrap()).unwrap();
    fs::write(&namesake, "(define value 1)").unwrap();
    let marker =
        LogIdentity::new(&RunPluginLocation::File(namesake.clone()), &namesake, &root).marker();
    let log_path = root.join(format!(
        "yinz-{}/yinz-log/yinz.log",
        nix::unistd::Uid::current()
    ));
    writeln!(
        fs::OpenOptions::new().append(true).open(log_path).unwrap(),
        "{marker} namesake"
    )
    .unwrap();
    let namesake_log = log("test-fixture.scm", None);
    assert_eq!(namesake_log["runtime"], "not loaded");
    assert_eq!(namesake_log["output"], format!("{marker} namesake\n"));
}

#[cfg(all(
    feature = "builtin-sdk-fixture",
    any(target_os = "linux", target_os = "macos")
))]
#[test]
fn builtin_sdk_resolution_live() {
    use std::{collections::BTreeSet, fs, time::Instant};
    use yinz_ipc::ipc::{ClientToServerMsg, IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::{
        cli::{PluginOperation, PluginRequest, PluginState},
        input::actions::Action,
    };

    const ALIAS: &str = "sdk-pane";
    const URL: &str = "yinz:test-fixture";
    const SDK: &str = "yinz-plugin-sdk";
    let session = Session::start_with_command(
        |dir, start| {
            start
                .env_remove("YINZ_COMPILATION_WORKER")
                .env_remove("YINZ_TEST_WORKER_GENERATION");
            let control = dir.canonicalize().unwrap().join("sdk-control");
            fs::write(&control, "initial").unwrap();
            let peer = std::env::var("YINZ_TEST_V1_RUNNER").unwrap();
            let manifest = dir.join("tools");
            fs::create_dir(&manifest).unwrap();
            fs::write(manifest.join("entry.data"), "logs").unwrap();
            fs::write(
                manifest.join("plugin.kdl"),
                "runner \"builtin-sdk\"\nentrypoint \"entry.data\"\n",
            )
            .unwrap();
            fs::write(
                dir.join("config.kdl"),
                format!(
                    r#"
load_plugins clear-defaults=true {{}}
detachable_panes false
plugin_runners {{ builtin-sdk {peer:?} "manifest-local" "fixture"; }}
plugins {{ {ALIAS} location="yinz:%74est-fixture" {{ test-control {control:?}; }}; test-fixture location="file:yinz/plugins/builtins/test-fixture.scm"; }}
"#
                ),
            )
            .unwrap();
        },
        true,
    );
    let deadline = || Instant::now() + yinz_test_support::default_timeout();
    let root = session.0.path();
    let control = root.canonicalize().unwrap().join("sdk-control");
    let manifest_trace = root.join("tools/calls");
    let configuration = json!({"test-control": control}).to_string();
    let exact_configuration = ["--configuration-json", configuration.as_str()];
    let select_configuration = |target: &str| {
        if target == URL {
            exact_configuration.as_slice()
        } else {
            &[]
        }
    };
    let log = |target: &str| {
        let mut args = vec!["plugins", "log", target, "--lines", "150", "--json"];
        args.extend_from_slice(select_configuration(target));
        success(session.run(&args, None))
    };
    let clients = |count| {
        let deadline = deadline();
        loop {
            let text = session.plugin_cli(&["action", "list-clients"]);
            let ids: Vec<u64> = text
                .lines()
                .skip(1)
                .map(|line| line.split_whitespace().next().unwrap().parse().unwrap())
                .collect();
            if ids.len() == count {
                break ids;
            }
            assert!(
                Instant::now() < deadline,
                "expected {count} terminal clients: {text}"
            );
        }
    };
    let wait_status = |target: &str, state: &str, predicate: &dyn Fn(&Value, &str) -> bool| {
        let deadline = deadline();
        loop {
            let record = log(target);
            let status = &record["plugins"][0];
            let output = record["output"].as_str().unwrap();
            if status["state"] == state && predicate(status, output) {
                break record;
            }
            assert!(
                Instant::now() < deadline,
                "{target} never reached {state}: {record}"
            );
        }
    };
    let _second = AttachedClient::new(root);
    let initial = clients(2);
    let install_dir = root.join("yinz/plugins");
    let stale = install_dir.join("builtins/test-fixture.scm");
    assert!(!stale.exists());
    let publisher = fs::File::open(&install_dir).unwrap();
    publisher.try_lock().unwrap();
    let (status, _, stderr) = yinz_server::plugin_authoring::worker::supervise(
        &mut session.cmd(&["action", "launch-or-focus-plugin", ALIAS]),
        &[],
        yinz_test_support::default_timeout(),
    )
    .expect("SDK admission must finish while builtin publication is locked");
    assert!(
        status.success(),
        "{status}: {}",
        String::from_utf8_lossy(&stderr)
    );
    let started = wait_status(ALIAS, "running", &|status, _| {
        status["clients"] == json!(initial)
    });
    let id = started["plugins"][0]["id"].as_u64().unwrap();
    let pane = format!("plugin_{id}");
    session.rendered(&pane, "initial:");
    publisher.unlock().unwrap();

    let generations = std::cell::RefCell::new(BTreeSet::new());
    let healthy = |target: &str, owners: &[u64], token: &str, new_owners: &[u64]| {
        let record = wait_status(target, "running", &|status, output| {
            status["clients"] == json!(owners)
                && new_owners.iter().all(|client| {
                    let guest =
                        format!("sdk-load {token} {URL} plugin={id} client={client} generation=");
                    output.lines().any(|line| line.contains(&guest))
                })
        });
        let status = &record["plugins"][0];
        assert_eq!(status["id"], id, "{record}");
        assert_eq!(status["location"], URL);
        assert_eq!(status["runner_name"], SDK);
        assert_eq!(status["protocol_version"], 1);
        assert_eq!(status["shared"], false);
        assert!(status["latest_error"].is_null(), "{record}");
        let output = record["output"].as_str().unwrap();
        for client in new_owners {
            let guest = format!("sdk-load {token} {URL} plugin={id} client={client} generation=");
            let generation: u64 = output
                .lines()
                .find_map(|line| line.split_once(&guest))
                .unwrap_or_else(|| panic!("{guest} missing from {output}"))
                .1
                .trim()
                .parse()
                .unwrap();
            assert!(
                generations.borrow_mut().insert(generation),
                "generation reused: {output}"
            );
            let host = format!("plugin={id} client={client} generation={generation} phase=load");
            assert!(
                output
                    .lines()
                    .any(|line| line.contains(&host) && line.contains("ok=true")),
                "{output}"
            );
        }
        session.rendered(&pane, &format!("{token}:"));
        assert!(!manifest_trace.exists());
    };
    healthy(ALIAS, &initial, "initial", &initial);
    fs::write(
        &stale,
        r#"(yinz-declare-pane) (define (render rows columns) "STALE_SCHEME")"#,
    )
    .unwrap();
    fs::copy(
        &stale,
        install_dir.join("builtins/test-fixture-unknown.scm"),
    )
    .unwrap();
    let reload = |target: &str, token: &str| {
        fs::write(&control, token).unwrap();
        let mut args = vec!["plugins", "reload", target, "--json"];
        args.extend_from_slice(select_configuration(target));
        let record = success(session.run(&args, None));
        assert_eq!(record["plugins"][0]["id"], id, "{record}");
    };
    for (target, token) in [(ALIAS, "alias"), (URL, "url"), (&pane, "id")] {
        reload(target, token);
        healthy(target, &initial, token, &initial);
    }
    for target in [ALIAS, URL, &pane] {
        let record = log(target);
        assert_eq!(record["plugins"][0]["id"], id);
        assert!(record["output"]
            .as_str()
            .unwrap()
            .contains(&format!("sdk-load id {URL} plugin={id}")));
    }

    fs::write(&control, "attach").unwrap();
    let _third = AttachedClient::new(root);
    let established = clients(3);
    let joining = |owners: &[u64], previous: &[u64]| {
        let added: Vec<_> = owners
            .iter()
            .copied()
            .filter(|id| !previous.contains(id))
            .collect();
        assert_eq!(added.len(), 1);
        added[0]
    };
    let third = joining(&established, &initial);
    // The new client may render elsewhere. Its guest Load identity and the host's
    // generation-specific Load record confirm that it owns a new copy.
    let attached = wait_status(ALIAS, "running", &|status, output| {
        status["clients"] == json!(established)
            && output.contains(&format!(
                "sdk-load attach {URL} plugin={id} client={third} generation="
            ))
    });
    let output = attached["output"].as_str().unwrap();
    let guest = format!("sdk-load attach {URL} plugin={id} client={third} generation=");
    let generation: u64 = output
        .lines()
        .find_map(|line| line.split_once(&guest))
        .unwrap()
        .1
        .trim()
        .parse()
        .unwrap();
    assert!(generations.borrow_mut().insert(generation));
    assert!(output.lines().any(|line| line.contains(&format!(
        "plugin={id} client={third} generation={generation} phase=load"
    )) && line.contains("ok=true")));

    fs::write(&control, "fail-attach").unwrap();
    let fourth_client = AttachedClient::new(root);
    let connected = clients(4);
    let fourth = joining(&connected, &established);
    wait_status(ALIAS, "running", &|status, output| {
        status["clients"] == json!(established)
            && status["latest_error"].is_null()
            && output.contains(&format!(
                "sdk-load fail-attach {URL} plugin={id} client={fourth} generation="
            ))
            && output.lines().any(|line| {
                line.contains(&format!("plugin={id} client={fourth} generation="))
                    && line.contains("phase=load")
                    && line.contains("ok=false")
            })
    });
    let retry_hint = format!("yinz plugins reload {pane}");
    fourth_client.2.wait_until_described(
        "the joining client's attachment error and reload hint",
        yinz_test_support::default_timeout(),
        |output| {
            let output = yinz_types::text::sanitize(&String::from_utf8_lossy(output));
            (output.contains("Plugin failed to load for this client")
                && output.contains(&retry_hint))
            .then_some(())
        },
        |output| yinz_types::text::sanitize(&String::from_utf8_lossy(output)),
    );
    session.rendered(&pane, "id:");
    drop(fourth_client);
    assert_eq!(clients(3), established);
    let pipe = session.run(
        &["pipe", "--plugin", ALIAS, "--name", "probe", "payload"],
        None,
    );
    failure(pipe, &format!("selected runner \"{SDK}\""));
    assert_eq!(log(ALIAS)["plugins"][0]["state"], "running");

    let gate = fs::OpenOptions::new().write(true).open(&control).unwrap();
    gate.lock().unwrap();
    reload(&pane, "fail-reload");
    let socket = root
        .join(yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR.as_str())
        .join("portable-test");
    let stream = yinz_ipc::consts::ipc_connect(&socket).unwrap();
    let mut pipe = IpcSenderWithContext::<ClientToServerMsg>::new(stream);
    let mut replies = pipe.get_receiver::<ServerToClientMsg>().unwrap();
    let mut receive = || {
        let deadline = deadline();
        loop {
            let (message, _) = replies
                .recv_server_msg_until(deadline)
                .msg()
                .expect("expected a reply on the queued pipe connection");
            if !matches!(message, ServerToClientMsg::UnblockInputThread) {
                return message;
            }
        }
    };
    pipe.send_client_msg(ClientToServerMsg::Action {
        action: Action::CliPipe {
            focus_plugin: false,
            pipe_id: "sdk-replacement".into(),
            name: Some("probe".into()),
            payload: Some("payload".into()),
            plugin: Some(pane.clone()),
            args: None,
            configuration: None,
            floating: None,
            in_place: None,
            launch_new: false,
            skip_cache: false,
            cwd: None,
            pane_title: None,
        },
        terminal_id: None,
        client_id: None,
        is_cli_client: true,
    })
    .unwrap();
    // Inspect goes through the same connection and plugin thread as the pipe. Its reply
    // confirms the pipe was handled while the replacement was still held in Load.
    pipe.send_client_msg(ClientToServerMsg::PluginRequest {
        request_id: "replacement-status".into(),
        request: PluginRequest {
            operation: PluginOperation::Inspect,
            target: Some(pane.clone()),
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    })
    .unwrap();
    let reply = receive();
    let ServerToClientMsg::PluginResponse { result, .. } = reply else {
        panic!("expected status while the pipe is queued, got {reply:?}");
    };
    assert_eq!(result.unwrap().plugins[0].state, PluginState::Loading);
    gate.unlock().unwrap();
    let reply = receive();
    let ServerToClientMsg::LogError { lines } = reply else {
        panic!("expected the queued pipe's terminal error, got {reply:?}");
    };
    assert!(
        lines.join("\n").contains("sdk-load fail-reload"),
        "{lines:?}"
    );
    let failed = wait_status(&pane, "failed", &|status, output| {
        status["clients"] == json!([])
            && output.contains(&format!("sdk-load fail-reload {URL} plugin={id}"))
    });
    assert_eq!(failed["plugins"][0]["location"], URL);
    assert!(
        failed["plugins"][0]["latest_error"]
            .as_str()
            .unwrap()
            .contains("sdk-load fail-reload"),
        "{failed}"
    );
    let output = failed["output"].as_str().unwrap();
    let pids: Vec<i32> = output
        .lines()
        .filter(|line| line.contains("sdk-load fail-reload"))
        .filter_map(|line| {
            line.split_once(" pid=")?
                .1
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .collect();
    assert!(!pids.is_empty(), "{output}");
    let retired_by = deadline();
    for pid in pids {
        loop {
            // Signal zero probes liveness without sending a signal.
            if unsafe { nix::libc::kill(pid, 0) } == -1
                && std::io::Error::last_os_error().raw_os_error() == Some(nix::libc::ESRCH)
            {
                break;
            }
            assert!(
                Instant::now() < retired_by,
                "failed SDK process {pid} remained alive"
            );
            std::thread::yield_now();
        }
    }
    reload(&pane, "recovered");
    healthy(&pane, &established, "recovered", &established);

    let unbound = "yinz:test-fixture-unknown";
    success(session.run(&["plugins", "start", unbound, "--json"], None));
    let unbound_record = wait_status(unbound, "failed", &|status, output| {
        status["clients"] == json!([]) && output.contains("unknown builtin SDK identity")
    });
    let failed_id = unbound_record["plugins"][0]["id"].as_u64().unwrap();
    let failed_id = format!("plugin_{failed_id}");
    for target in [unbound, &failed_id] {
        let status = session.plugin_cli(&["plugins", "status", target]);
        assert!(
            status.starts_with(&format!("{failed_id} failed {unbound}")),
            "{status}"
        );
        assert!(!status.contains("runner:"), "{status}");
    }
    assert!(!manifest_trace.exists());

    let explicit = url::Url::from_file_path(stale.canonicalize().unwrap()).unwrap();
    session.load_plugin(explicit.as_str());
    let file = wait_status(explicit.as_str(), "running", &|_, _| true);
    let file_id = file["plugins"][0]["id"].as_u64().unwrap();
    assert_ne!(file_id, id);
    assert_eq!(file["plugins"][0]["location"], explicit.as_str());
    session.rendered(&format!("plugin_{file_id}"), "STALE_SCHEME");
    let shadow = success(session.run(&["plugins", "start", "test-fixture", "--json"], None));
    assert_eq!(shadow["plugins"][0]["id"], file_id);
    assert_eq!(log("test-fixture")["plugins"][0]["id"], file_id);
    assert_eq!(log(URL)["plugins"][0]["id"], id);
    let stopped = success(session.run(&["plugins", "stop", "test-fixture", "--json"], None));
    assert_eq!(stopped["plugins"][0]["id"], file_id);
    assert_eq!(log(URL)["plugins"][0]["state"], "running");

    success(session.run(&["plugins", "start", "./tools", "--json"], None));
    let manifest = wait_status("./tools", "running", &|_, output| {
        output.contains("output-tools")
    });
    assert_eq!(manifest["plugins"][0]["runner_name"], "script");
    assert!(fs::read_to_string(manifest_trace)
        .unwrap()
        .contains("init tools"));
}

#[cfg(all(
    feature = "builtin-sdk-fixture",
    any(target_os = "linux", target_os = "macos")
))]
fn sdk_host_session(permission_race: bool) -> Session {
    Session::start_with_command(
        |dir, start| {
            start
                .env_remove("YINZ_COMPILATION_WORKER")
                .env_remove("YINZ_TEST_WORKER_GENERATION");
            let gate = dir.canonicalize().unwrap().join("sdk-permission-gate");
            std::fs::write(&gate, "").unwrap();
            let config = r#"
load_plugins clear-defaults=true {}
detachable_panes false
keybinds clear-defaults=true { normal { bind "F9" { NoOp; }; }; }
plugins {
    sdk-pane location="yinz:test-fixture-conditional" {
        shared "true"
        label "SDK_FRAME"
        SDK_PERMISSION_GATE
    }
    sdk-headless location="yinz:test-fixture-conditional" { duplicate_focused "true"; label "SDK_HEADLESS"; }
    sdk-bad-pane location="yinz:test-fixture-conditional" { test-describe-mismatch "true"; label "BAD_PANE"; }
    sdk-bad-headless location="yinz:test-fixture-conditional" {
        duplicate_focused "true"
        test-describe-mismatch "true"
        label "BAD_HEADLESS"
    }
}
"#;
            let gate_setting = permission_race.then(|| format!("permission-gate {gate:?}"));
            std::fs::write(
                dir.join("config.kdl"),
                config.replace(
                    "SDK_PERMISSION_GATE",
                    gate_setting.as_deref().unwrap_or_default(),
                ),
            )
            .unwrap();
        },
        true,
    )
}

#[cfg(all(
    feature = "builtin-sdk-fixture",
    any(target_os = "linux", target_os = "macos")
))]
fn wait_sdk_log(session: &Session, plugin: &str, state: &str, text: &str) -> Value {
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    loop {
        let record = success(session.run(
            &["plugins", "log", plugin, "--json", "--lines", "150"],
            None,
        ));
        if record["plugins"][0]["state"] == state
            && record["output"].as_str().unwrap().contains(text)
        {
            return record;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{plugin}: waiting for {text:?} in state {state}: {record}"
        );
    }
}

#[cfg(all(
    feature = "builtin-sdk-fixture",
    any(target_os = "linux", target_os = "macos")
))]
#[test]
fn builtin_sdk_rejects_mismatched_describe() {
    for (plugin, expected, text) in [
        ("sdk-pane", "running", "load SDK_FRAME"),
        ("sdk-headless", "running", "headless refusal"),
        ("sdk-bad-pane", "failed", "disagrees with runner Describe"),
        (
            "sdk-bad-headless",
            "failed",
            "disagrees with runner Describe",
        ),
    ] {
        let session = sdk_host_session(false);
        let launch = session.run(&["action", "launch-or-focus-plugin", plugin], None);
        if expected == "running" {
            output_text(launch);
        }
        let log = wait_sdk_log(&session, plugin, expected, text);
        let output = log["output"].as_str().unwrap();
        if expected == "failed" {
            assert!(
                !output.contains("conditional load") && !output.contains("render BAD"),
                "{output}"
            );
        }
        if plugin.ends_with("headless") {
            let id = &log["plugins"][0]["id"];
            let panes = success(session.run(&["action", "list-panes", "--json"], None));
            assert!(
                !panes
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|pane| pane["is_plugin"] == true && &pane["id"] == id),
                "{panes}"
            );
        }
    }
}

#[cfg(all(
    feature = "builtin-sdk-fixture",
    any(target_os = "linux", target_os = "macos")
))]
#[test]
fn builtin_sdk_shared_host_semantics() {
    let mut session = sdk_host_session(true);
    session.load_plugin("sdk-pane");
    let loaded = wait_sdk_log(&session, "sdk-pane", "running", "permission client=");
    let state = &loaded["plugins"][0];
    let owner = state["clients"][0].as_u64().unwrap();
    let id = state["id"].as_u64().unwrap();
    let pane = format!("plugin_{id}");
    assert_eq!(state["shared"], true);
    assert_eq!(
        loaded["output"]
            .as_str()
            .unwrap()
            .matches("conditional load")
            .count(),
        1
    );
    session.rendered(&pane, &format!("SDK_FRAME client={owner}"));
    wait_sdk_log(
        &session,
        &pane,
        "running",
        &format!(r#"keys client={owner} normal=["F9"]"#),
    );

    let control = session.0.path().join("sdk-permission-gate");
    let gate = std::fs::OpenOptions::new()
        .write(true)
        .open(&control)
        .unwrap();
    gate.lock().unwrap();
    let peer =
        AttachedClient::with_options(session.0.path(), &["options", "--default-mode", "pane"]);
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    let peer_id: u64 = loop {
        if let Ok(value) = std::fs::read_to_string(control.with_extension("ready"))
            && let Ok(id) = value.parse()
        {
            break id;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "peer did not acknowledge the request"
        );
        session.plugin_cli(&["action", "list-clients"]);
    };
    assert_ne!(peer_id, owner);
    drop(peer);
    while session
        .plugin_cli(&["action", "list-clients"])
        .lines()
        .skip(1)
        .count()
        != 1
    {
        assert!(std::time::Instant::now() < deadline);
    }
    gate.unlock().unwrap();

    session.plugin_cli(&["action", "switch-mode", "locked"]);
    let observed = wait_sdk_log(
        &session,
        "sdk-pane",
        "running",
        &format!("mode permission client={owner} Ok(Granted)"),
    );
    let output = observed["output"].as_str().unwrap();
    assert_eq!(output.matches("conditional load").count(), 1, "{output}");
    assert!(
        output
            .lines()
            .any(|line| line.contains(&format!("mode client={peer_id} Some(Pane)"))),
        "{output}"
    );
    assert!(
        !output.contains(&format!("mode permission client={peer_id}")),
        "{output}"
    );
    let survivor_client =
        AttachedClient::with_options(session.0.path(), &["options", "--default-mode", "tab"]);
    let joined = wait_sdk_log(&session, &pane, "running", r#"normal=["F10"]"#);
    let joined_output = joined["output"].as_str().unwrap();
    let survivor: u64 = joined_output
        .lines()
        .filter_map(|line| line.split_once("keys client=").map(|(_, value)| value))
        .find_map(|line| line.trim_end().strip_suffix(r#" normal=["F10"]"#))
        .unwrap()
        .parse()
        .unwrap();
    assert_ne!(survivor, owner);
    assert!(!joined_output.contains(&format!(r#"keys client={owner} normal=["F10"]"#)));
    assert_eq!(joined_output.matches("conditional load").count(), 1);
    let survivor_frame = format!("SDK_FRAME client={survivor}");
    survivor_client.2.wait_until_described(
        "the peer's SDK frame while the owner is still attached",
        yinz_test_support::default_timeout(),
        |bytes| {
            String::from_utf8_lossy(bytes)
                .contains(&survivor_frame)
                .then_some(())
        },
        |bytes| yinz_types::text::sanitize(&String::from_utf8_lossy(bytes)),
    );
    session.rendered(&pane, &format!("SDK_FRAME client={owner}"));

    drop(session.2.take());
    session.rendered(&pane, &format!("SDK_FRAME client={survivor}"));
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    let before = loop {
        let record = wait_sdk_log(&session, &pane, "running", "conditional load");
        if record["plugins"][0]["clients"] == json!([survivor]) {
            break record;
        }
        assert!(std::time::Instant::now() < deadline, "{record}");
    };
    let before_output = before["output"].as_str().unwrap();
    assert_eq!(before_output.matches("conditional load").count(), 1);

    session.plugin_cli(&["plugins", "reload", &pane]);
    let replaced = wait_sdk_log(
        &session,
        &pane,
        "running",
        &format!("conditional load client={survivor} generation="),
    );
    assert_eq!(replaced["plugins"][0]["clients"], json!([survivor]));
    let output = replaced["output"].as_str().unwrap();
    assert_eq!(output.matches("unload SDK_FRAME").count(), 1, "{output}");
    assert_eq!(output.matches("conditional load").count(), 2, "{output}");
    assert!(
        output.contains("\"label\": \"SDK_FRAME\"") && output.contains("\"shared\": \"true\""),
        "{output}"
    );
    let loads: Vec<(u64, i32)> = output
        .lines()
        .filter(|line| line.contains("conditional load client="))
        .map(|line| {
            let (_, identity) = line.split_once(" generation=").unwrap();
            let (generation, process) = identity.split_once(" pid=").unwrap();
            let (pid, _) = process.split_once(" config=").unwrap();
            (generation.parse().unwrap(), pid.parse().unwrap())
        })
        .collect();
    let [(original_generation, _), (replacement_generation, replacement_pid)] = loads[..] else {
        panic!("expected two SDK loads: {output}");
    };
    assert_ne!(original_generation, replacement_generation);
    session.rendered(&pane, &format!("SDK_FRAME client={survivor}"));
    session.plugin_cli(&["plugins", "stop", &pane]);

    // Stop acknowledges scheduling. Once the runner is reaped, no more unloads can run.
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    loop {
        match nix::sys::signal::kill(nix::unistd::Pid::from_raw(replacement_pid), None) {
            Err(nix::errno::Errno::ESRCH) => break,
            Ok(()) => assert!(
                std::time::Instant::now() < deadline,
                "stopped SDK runner {replacement_pid} was not reaped"
            ),
            Err(error) => panic!("checking stopped SDK runner {replacement_pid}: {error}"),
        }
        std::thread::yield_now();
    }
    let stopped = success(session.run(
        &["plugins", "log", "sdk-pane", "--json", "--lines", "150"],
        None,
    ));
    let output = stopped["output"].as_str().unwrap();
    let unloads: Vec<u64> = output
        .lines()
        .filter_map(|line| line.split_once("unload SDK_FRAME generation="))
        .map(|(_, generation)| generation.trim().parse().unwrap())
        .collect();
    assert_eq!(
        unloads,
        [original_generation, replacement_generation],
        "{output}"
    );
}

fn shared_test_client(dir: &Path) -> (AttachedClient, std::fs::File) {
    // Apply incremental terminal updates so waits inspect only the current frame.
    AttachedClient::attach(dir, &[], 400, |mut reader, output| {
        let mut grid = yinz_server::panes::Grid::new(
            60,
            400,
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            Default::default(),
            false,
            true,
            true,
            true,
            false,
        );
        let mut parser = vte::Parser::new();
        let mut buffer = [0; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    parser.advance(&mut grid, &buffer[..n]);
                    *output.lock() = grid.dump_screen(false).into_bytes();
                },
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    })
}

fn shared_test_session(stale: bool) -> Session {
    let session = Session::start_with_command(
        |dir, start| {
            // SDK supervision verifies the running server executable.
            start
                .env_remove("YINZ_COMPILATION_WORKER")
                .env_remove("YINZ_TEST_WORKER_GENERATION");
            let old = dir.join("yinz/plugins/builtins/shared-test.scm");
            assert!(!old.exists());
            if stale {
                std::fs::write(old, "(error \"obsolete entrypoint\")").unwrap();
            }
            std::fs::write(
                dir.join("steel.scm"),
                r#"(yinz-declare-pane) (define (render rows columns) "STEEL_ONE")"#,
            )
            .unwrap();
            std::fs::write(
                dir.join("config.kdl"),
                format!(
                    r#"
load_plugins clear-defaults=true {{}}
detachable_panes false
plugins {{
    together location="yinz:shared-test" {{ shared true; }}
    steel location="{}"
}}
keybinds {{ locked {{ bind "z" {{ SwitchToMode "Normal"; }}; }}; }}
"#,
                    url::Url::from_file_path(dir.join("steel.scm")).unwrap()
                ),
            )
            .unwrap();
        },
        false,
    );
    let identity = json!({"location":"yinz:shared-test","runner_kind":"sdk"});
    let list = success(session.run(&["plugins", "list"], None));
    assert!(list["builtins"].as_array().unwrap().contains(&identity));
    for target in ["together", "yinz:shared-test"] {
        let report = success(session.run(&["plugins", "check", target, "--json"], None));
        assert_eq!(report["builtin"], identity);
        assert_eq!(report["pane"], "yes");
    }
    session
}

fn shared_test_clients(session: &Session, count: usize) -> Vec<u64> {
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    loop {
        let text = session.plugin_cli(&["action", "list-clients"]);
        let mut ids: Vec<u64> = text
            .lines()
            .skip(1)
            .map(|line| line.split_whitespace().next().unwrap().parse().unwrap())
            .collect();
        if ids.len() == count {
            ids.sort_unstable();
            return ids;
        }
        assert!(std::time::Instant::now() < deadline, "{text}");
    }
}

fn shared_test_frame(client: &AttachedClient, parts: &[&str]) {
    let normalize = |bytes: &Vec<u8>| {
        String::from_utf8_lossy(bytes)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    client.2.wait_until_described(
        &format!("{parts:?}"),
        yinz_test_support::default_timeout(),
        |bytes| {
            let text = normalize(bytes);
            parts.iter().all(|part| text.contains(part)).then_some(())
        },
        normalize,
    );
}

#[test]
fn shared_test_attachments_and_departures() {
    for remove_owner in [false, true] {
        let session = shared_test_session(false);
        let (owner, mut first) = shared_test_client(session.0.path());
        let a = shared_test_clients(&session, 1)[0];
        session.load_plugin("together");
        shared_test_frame(
            &owner,
            &[&format!("you are client {a} owner: {a}"), "total: 0"],
        );
        let (peer, mut second) = shared_test_client(session.0.path());
        let b = shared_test_clients(&session, 2)[1];
        // Joining reuses the instance. The next key requests the first shared redraw.
        shared_test_frame(&peer, &["shared-test"]);
        first.write_all(b"x").unwrap();
        shared_test_frame(
            &peer,
            &[
                &format!("you are client {b}"),
                &format!("your presses: 0 total: 1 last presser: {a}"),
            ],
        );
        second.write_all(b"m").unwrap();
        let sweep = format!("owner: {a} rendered for: [ClientId({a}), ClientId({b})]");
        let counts = format!("per client: {a} -> 1 {b} -> 1");
        for client in [&owner, &peer] {
            shared_test_frame(
                client,
                &[
                    &sweep,
                    &counts,
                    &format!("your presses: 1 total: 2 last presser: {b}"),
                ],
            );
        }
        // Only the locked peer consumes z as a mode switch.
        first.write_all(b"z").unwrap();
        shared_test_frame(
            &peer,
            &[&format!("your presses: 1 total: 3 last presser: {a}")],
        );
        second.write_all(b"zx").unwrap();
        shared_test_frame(
            &owner,
            &[&format!("your presses: 2 total: 4 last presser: {b}")],
        );
        let (survivor, mut input, id) = if remove_owner {
            drop(owner);
            (peer, second, b)
        } else {
            drop(peer);
            (owner, first, a)
        };
        assert_eq!(shared_test_clients(&session, 1), [id]);
        input.write_all(b"x").unwrap();
        shared_test_frame(&survivor, &["your presses: 3 total: 5"]);
        input.write_all(b"x").unwrap();
        let counts = if remove_owner {
            format!("{a} -> 2 {b} -> 4")
        } else {
            format!("{a} -> 4 {b} -> 2")
        };
        shared_test_frame(
            &survivor,
            &[
                &format!("owner: {id} rendered for: [ClientId({id})]"),
                "your presses: 4 total: 6",
                &counts,
            ],
        );
    }
}

#[test]
fn shared_test_private_reload_with_steel_and_stale_install() {
    for stale in [false, true] {
        let session = shared_test_session(stale);
        let (owner, mut first) = shared_test_client(session.0.path());
        let a = shared_test_clients(&session, 1)[0];
        session.load_plugin("steel");
        let steel = session.plugin_pane("steel");
        session.rendered(&steel, "STEEL_ONE");
        let url = "yinz:shared-test";
        session.load_plugin(url);
        let pane = session.plugin_pane(url);
        shared_test_frame(&owner, &["STEEL_ONE", "your presses: 0 total: 0"]);
        first.write_all(b"x").unwrap();
        shared_test_frame(
            &owner,
            &[&format!("your presses: 1 total: 1 last presser: {a}")],
        );
        let panes = success(session.run(&["action", "list-panes", "--json"], None));
        assert!(
            panes
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["plugin_url"] == url && p["title"] == "shared-test"),
            "{panes}"
        );
        let (peer, mut second) = shared_test_client(session.0.path());
        let b = shared_test_clients(&session, 2)[1];
        shared_test_frame(
            &peer,
            &[&format!("you are client {b}"), "your presses: 0 total: 0"],
        );
        second.write_all(b"xx").unwrap();
        shared_test_frame(
            &peer,
            &[&format!("your presses: 2 total: 2 last presser: {b}")],
        );
        drop(peer);
        assert_eq!(shared_test_clients(&session, 1), [a]);
        first.write_all(b"x").unwrap();
        shared_test_frame(
            &owner,
            &[&format!("your presses: 2 total: 2 last presser: {a}")],
        );
        session.reload_plugin(url, &pane, "your presses: 0");
        shared_test_frame(&owner, &["your presses: 0 total: 0 last presser: -"]);
        first.write_all(b"x").unwrap();
        shared_test_frame(&owner, &["your presses: 1 total: 1"]);
        std::fs::write(
            session.0.path().join("steel.scm"),
            r#"(yinz-declare-pane) (define (render rows columns) "STEEL_TWO")"#,
        )
        .unwrap();
        session.reload_plugin("steel", &steel, "STEEL_TWO");
        shared_test_frame(&owner, &["STEEL_TWO", "your presses: 1 total: 1"]);
    }
}
