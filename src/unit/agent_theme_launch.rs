//! The managed launcher resolves in its final environment and supervises the provider.
use super::*;
use base64::Engine;
use nix::libc;
use yinz_types::agent::theme::{AgentThemeEvent, AgentThemeSnapshot, Availability, SourceColor};

fn provider_command(root: &Path, executable: &Path, kind: &str) -> Command {
    let mut cmd = command(root);
    cmd.env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("YINZ_AGENT_THEME_REF")
        .env_remove("YINZ_AGENT_THEME_HOST_PID")
        .env_remove("YINZ_REMOTE_PANE_TOKEN")
        .env("YINZ_PANE_ID", "99")
        .args(["agent", kind, "--command"])
        .arg(executable)
        .args(["--", "argument preserved"]);
    cmd
}

fn terminal_output(command: &mut Command) -> Output {
    terminal_output_with_input(command, b"")
}

fn terminal_output_with_input(command: &mut Command, input: &[u8]) -> Output {
    terminal_run(command, input, None).0
}

fn supervised_run(root: &Path, command: &mut Command) -> (Output, AgentThemeSnapshot) {
    let dir = root.join("cv1/pty");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("abcdef012345.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    command.env("YINZ_AGENT_THEME_REF", "abcdef012345");
    let (output, snapshot) = terminal_run(command, b"", Some(listener));
    std::fs::remove_file(path).unwrap();
    assert_eq!(events(&output.stdout).len(), 2);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("yinz-agent-theme-resolved"));
    (output, snapshot.unwrap())
}

fn terminal_run(
    command: &mut Command,
    input: &[u8],
    supervisor: Option<std::os::unix::net::UnixListener>,
) -> (Output, Option<AgentThemeSnapshot>) {
    use std::{io::Read, os::unix::process::CommandExt};
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut termios = nix::sys::termios::tcgetattr(&pty.slave).unwrap();
    nix::sys::termios::cfmakeraw(&mut termios);
    nix::sys::termios::tcsetattr(&pty.slave, nix::sys::termios::SetArg::TCSANOW, &termios).unwrap();
    let slave = std::fs::File::from(pty.slave);
    // Bash uses stderr for job control, so it must share the test terminal.
    command
        .stdin(slave.try_clone().unwrap())
        .stderr(slave.try_clone().unwrap())
        .stdout(slave);
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().unwrap();
    // Close the Command's slave handles before waiting for PTY EOF.
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut master = std::fs::File::from(pty.master);
    master.write_all(input).unwrap();
    let mut writer = master.try_clone().unwrap();
    let reader = std::thread::spawn(move || {
        let mut bytes = vec![];
        let mut buffer = [0; 8192];
        loop {
            match master.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&buffer[..n]),
                Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => panic!("PTY read: {e}"),
            }
        }
        bytes
    });
    let snapshot = supervisor.map(|listener| {
        use yinz_process::pty_host::protocol::{read_msg, ServerToHostMsg};
        // Withhold all acknowledgements. The UI finishes a split SGR only
        // after the resolution arrives on the control channel.
        let receive = || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(yinz_test_support::default_timeout()))
                .unwrap();
            let msg = read_msg::<ServerToHostMsg, _>(&mut stream)
                .unwrap()
                .unwrap();
            (stream, msg)
        };
        let (_start, ServerToHostMsg::AgentTheme(start)) = receive() else {
            panic!("missing start")
        };
        assert!(start.snapshot.unwrap().is_detection_pending());
        let (stream, ServerToHostMsg::ResolveAgentTheme(reply)) = receive() else {
            panic!("missing resolution")
        };
        assert_eq!(reply.launch_id, start.launch_id);
        drop(stream);
        writer.write_all(b"finish\n").unwrap();
        let (_end, ServerToHostMsg::AgentTheme(end)) = receive() else {
            panic!("missing end")
        };
        assert_eq!(end.launch_id, start.launch_id);
        assert!(end.snapshot.is_none());
        reply.snapshot.unwrap()
    });
    let mut output = child.wait_with_output().unwrap();
    output.stdout = reader.join().unwrap();
    (output, snapshot)
}

fn events(bytes: &[u8]) -> Vec<AgentThemeEvent> {
    String::from_utf8_lossy(bytes)
        .split("\x1b]777;yinz-agent-theme;")
        .skip(1)
        .map(|part| {
            serde_json::from_slice(
                &base64::engine::general_purpose::STANDARD
                    .decode(part.split("\x1b\\").next().unwrap())
                    .unwrap(),
            )
            .unwrap()
        })
        .collect()
}

fn launch(root: &Path, executable: &Path, target: &str) -> (AgentThemeSnapshot, Output) {
    let (output, snapshot) = supervised_run(
        root,
        provider_command(root, executable, "claude").env("YINZ_BUBBLEWRAP", target),
    );
    let events = events(&output.stdout);
    assert!(events[0].snapshot.as_ref().unwrap().is_detection_pending());
    assert_eq!(events[0].launch_id, events[1].launch_id);
    assert!(events[1].snapshot.is_none());
    (snapshot, output)
}

#[test]
fn managed_launches_snapshot_each_final_home_and_exec_after_resolution_failure() {
    let homes = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let executable = homes[0].path().join("claude");
    yinz_test_support::write_warm_script(
        &executable,
        r#"
if [ "$1" = --version ]; then printf '%s\n' '2.1.296 (Claude Code)'; exit; fi
printf '\033[32mprovider:%s\033[0m' "$1"
read -r finish
exit 42
"#,
    );
    for (index, theme) in ["dark", "light-ansi"].iter().enumerate() {
        std::fs::write(
            homes[index].path().join(".claude.json"),
            json!({"theme":theme}).to_string(),
        )
        .unwrap();
    }
    let (first, first_output) = launch(homes[0].path(), &executable, "0");
    let (second, _) = launch(homes[1].path(), &executable, "1");
    assert_eq!(first.theme, "dark");
    assert_eq!(second.theme, "light-ansi");
    assert_eq!(first_output.status.code(), Some(42));
    assert!(first_output
        .stdout
        .windows(b"\x1b[32mprovider:argument preserved\x1b[0m".len())
        .any(|bytes| bytes == b"\x1b[32mprovider:argument preserved\x1b[0m"));
    assert!(first
        .definitions
        .iter()
        .any(|d| d.token == "success" && matches!(d.color, SourceColor::Rgb(..))));
    std::fs::write(homes[0].path().join(".claude.json"), "{").unwrap();
    let (unavailable, output) = launch(homes[0].path(), &executable, "0");
    assert!(matches!(
        unavailable.availability,
        Availability::Unavailable(_)
    ));
    assert!(unavailable.definitions.is_empty());
    assert_eq!(output.status.code(), Some(42));
    assert!(output
        .stdout
        .windows(b"\x1b[32mprovider:argument preserved\x1b[0m".len())
        .any(|bytes| bytes == b"\x1b[32mprovider:argument preserved\x1b[0m"));
    assert_eq!(first.theme, "dark");
}

#[test]
#[cfg(target_os = "linux")]
#[ignore = "requires Bubblewrap user namespaces"]
fn real_bubblewrap_launch_reads_the_mounted_configuration() {
    // `--dev /dev` below would hide a fixture under /dev/shm.
    let temp = tempfile::tempdir_in(yinz_test_support::sandbox_fixture_parent()).unwrap();
    let outside = temp.path().join("outside");
    let inside = temp.path().join("inside");
    for (home, theme) in [(&outside, "dark"), (&inside, "light-ansi")] {
        std::fs::create_dir(home).unwrap();
        std::fs::write(
            home.join(".claude.json"),
            json!({"theme":theme}).to_string(),
        )
        .unwrap();
    }
    let executable = temp.path().join("claude");
    yinz_test_support::write_warm_script(
        &executable,
        "if [ \"$1\" = --version ]; then printf '%s\\n' '2.1.296 (Claude Code)'; exit; fi\nread -r finish\n",
    );
    let (output, snapshot) = supervised_run(
        temp.path(),
        Command::new("bwrap")
            .args(["--ro-bind", "/", "/", "--bind"])
            .arg(temp.path())
            .arg(temp.path())
            .arg("--bind")
            .arg(&inside)
            .arg(&outside)
            .args(["--dev", "/dev", "--unshare-user", "--chdir"])
            .arg(&outside)
            .arg("--")
            .arg(env!("CARGO_BIN_EXE_yinz"))
            .args(["agent", "claude", "--command"])
            .arg(&executable)
            .env("HOME", &outside)
            .env("TMPDIR", temp.path())
            .env("YINZ_SOCKET_DIR", temp.path())
            .env("YINZ_PANE_ID", "99")
            .env("YINZ_BUBBLEWRAP", "1")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("YINZ_PANE_REF")
            .env_remove("YINZ_REMOTE_PANE_TOKEN")
            .env_remove("YINZ_AGENT_THEME_REF")
            .stdin(Stdio::null()),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !matches!(snapshot.availability, Availability::Unavailable(_)),
        "{:?}",
        snapshot.availability
    );
    assert_eq!(snapshot.theme, "light-ansi");
    assert_eq!(
        std::fs::read_to_string(outside.join(".claude.json")).unwrap(),
        r#"{"theme":"dark"}"#
    );
}

#[test]
fn provider_runs_while_the_version_probe_is_blocked() {
    for kind in ["claude", "codex", "codex-untracked"] {
        let root = tempfile::tempdir().unwrap();
        nix::unistd::mkfifo(&root.path().join("gate"), nix::sys::stat::Mode::S_IRWXU).unwrap();
        let executable = root.path().join("provider");
        yinz_test_support::write_warm_script(
            &executable,
            r#"
case "$1" in
    --version)
        read -r ready < "$HOME/gate"
        echo "$VERSION"
        exit ;;
    app-server)
        read -r init
        echo '{"id":1,"result":{}}'
        read -r initialized
        read -r request
        echo '{"id":2,"result":{"config":{"tui":{"theme":"ansi"}}}}'
        exit ;;
esac
printf 'UI_READY\033[38;'
echo ready > "$HOME/gate"
read -r finish
printf '5;42mTEXT'
"#,
        );
        let mut cmd = provider_command(root.path(), &executable, kind);
        cmd.env(
            "VERSION",
            if kind == "claude" {
                "2.1.296 (Claude Code)"
            } else {
                "codex-cli 0.162.1"
            },
        );
        let (output, snapshot) = supervised_run(root.path(), &mut cmd);
        assert_eq!(
            snapshot.theme,
            if kind == "claude" { "dark" } else { "ansi" }
        );
        assert!(String::from_utf8_lossy(&output.stdout)
            .contains("\x1b\\UI_READY\x1b[38;5;42mTEXT\x1b]777;"));
    }
}

#[test]
fn exiting_ui_cancels_a_blocked_theme_probe() {
    let root = tempfile::tempdir().unwrap();
    nix::unistd::mkfifo(&root.path().join("gate"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    let fifo = root.path().join("helper");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut helper = std::fs::File::open(fifo).unwrap();
        tx.send(helper.read(&mut [0]).unwrap()).unwrap();
    });
    let executable = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &executable,
        r#"
if [ "$1" = --version ]; then
    /bin/sh -c 'echo started > "$HOME/gate"; exec /bin/sleep 60' > "$HOME/helper"
    exit
fi
read -r started < "$HOME/gate"
exit 42
"#,
    );
    let output = terminal_output(&mut provider_command(root.path(), &executable, "claude"));
    assert_eq!(output.status.code(), Some(42));
    // The grandchild acquired the FIFO before allowing the UI to exit.
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap(),
        0
    );
    reader.join().unwrap();
    let reports = events(&output.stdout);
    assert_eq!(reports.len(), 2);
    assert!(reports[0].snapshot.as_ref().unwrap().is_detection_pending());
    assert!(reports[1].snapshot.is_none());
}

#[test]
fn pipes_and_redirected_files_receive_exact_json_without_palette_probes() {
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &executable,
        r#"
if [ "$1" = --version ]; then touch "$HOME/probed"; exit 9; fi
printf '%s' '{"result":"argument preserved"}'
"#,
    );
    // Unavailable/malformed resolution must be entirely bypassed with nonterminal stdout.
    std::fs::write(root.path().join(".claude.json"), "{").unwrap();
    for kind in ["claude", "codex-untracked", "codex"] {
        let output = provider_command(root.path(), &executable, kind)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, br#"{"result":"argument preserved"}"#);
        let file = tempfile::tempfile().unwrap();
        let status = provider_command(root.path(), &executable, kind)
            .stdout(file.try_clone().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        use std::io::{Read, Seek};
        let mut file = file;
        file.rewind().unwrap();
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, output.stdout);
        assert!(!root.path().join("probed").exists());
    }
}

#[test]
fn terminal_spawn_failures_and_signals_close_the_launch() {
    use std::os::unix::process::ExitStatusExt;
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("missing");
    for kind in ["claude", "codex-untracked", "codex"] {
        let output = terminal_output(&mut provider_command(root.path(), &executable, kind));
        assert!(!output.status.success());
        let events = events(&output.stdout);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].launch_id, events[1].launch_id);
        assert!(events[1].snapshot.is_none());
    }
    yinz_test_support::write_warm_script(
        &executable,
        r#"
if [ "$1" = --version ]; then echo '2.1.296 (Claude Code)'; exit; fi
kill -TERM $$
"#,
    );
    for kind in ["claude", "codex-untracked", "codex"] {
        let output = terminal_output(&mut provider_command(root.path(), &executable, kind));
        assert_eq!(output.status.signal(), Some(libc::SIGTERM));
        let events = events(&output.stdout);
        assert_eq!(events.len(), 2);
        assert!(events[1].snapshot.is_none());
    }
}

fn replay_terminal(output: &[u8]) -> yinz_panes::panes::TerminalPane {
    use yinz_panes::pane::TerminalPaneOps;
    use yinz_panes::panes::{PaneEnvironment, TerminalPane};
    let mut size = yinz_types::pane_size::PaneGeom::default();
    size.cols.set_inner(160);
    size.rows.set_inner(20);
    let mut pane = TerminalPane::new(
        yinz_panes::TerminalId::new(1),
        size,
        Default::default(),
        0,
        String::new(),
        None,
        None,
        None,
        &PaneEnvironment::default(),
    );
    for bytes in output.chunks(7) {
        pane.handle_pty_bytes(bytes.to_vec());
    }
    pane
}

#[test]
fn killed_provider_leaves_shell_status_prompt_and_web_snapshot_readable() {
    use yinz_panes::pane::TerminalPaneOps;
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &provider,
        r#"
if [ "$1" = --version ]; then exit 1; fi
printf 'AGENT\033]2;unfinished'
kill -KILL $$
"#,
    );
    // A missing listener leaves the final marker as the only boundary.
    let mut shell = isolated_command_at(root.path(), Path::new("/bin/bash"));
    shell
        .env("YINZ_PANE_ID", "99")
        .env("YINZ_AGENT_THEME_REF", "abcdef012345")
        .env_remove("YINZ_AGENT_THEME_HOST_PID")
        .env_remove("YINZ_REMOTE_PANE_TOKEN")
        .env("YINZ_LAUNCHER", env!("CARGO_BIN_EXE_yinz"))
        .env("PROVIDER", &provider)
        .args([
            "-c",
            r#"
"$YINZ_LAUNCHER" agent claude --command "$PROVIDER"
printf '\r\nSHELL_STATUS=%s\r\nPROMPT> echo ok\r\nok' "$?"
"#,
        ]);
    let output = terminal_output(&mut shell);
    assert!(output.status.success(), "{output:?}");
    let launches = events(&output.stdout);
    assert_eq!(launches.len(), 2);
    assert_eq!(launches[0].launch_id, launches[1].launch_id);
    assert!(launches[1].snapshot.is_none());
    let raw = String::from_utf8_lossy(&output.stdout);
    assert!(
        raw.contains("AGENT\x1b]2;unfinished\x1b]777;yinz-agent-theme;"),
        "{raw:?}"
    );
    let mut pane = replay_terminal(&output.stdout);
    let screen = pane.grid().dump_screen(false);
    assert!(screen.contains("AGENT"), "{screen:?}");
    assert!(
        screen.contains("SHELL_STATUS=137\nPROMPT> echo ok\nok"),
        "{screen:?}"
    );
    let frame = pane.web_terminal_frame(None).unwrap();
    assert!(frame.snapshot);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(frame.data)
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("PROMPT> echo ok"));
}

#[test]
fn shell_launches_have_distinct_lifetimes_and_stop_resume_preserves_terminal_input() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &provider,
        r#"
if [ "$1" = --version ]; then echo '2.1.296 (Claude Code)'; exit; fi
if [ "$STOP" = yes ]; then
    printf 'BEFORE_STOP'
    kill -STOP $$
    if [ "$BUSY" = yes ]; then
        echo busy > "$HOME/busy"
        read -r go < "$HOME/go"
        printf '\033[38;'
        echo split > "$HOME/busy"
        # Complete the same color command once the launcher hands us the tty.
        while [ "$(ps -o tpgid= -p $$ | tr -d ' ')" != "$$" ]; do :; done
        printf '5;42mTEXT'
    fi
    read -r answer
    printf 'AFTER_RESUME:%s' "$answer"
else
    printf 'PROVIDER'
fi
"#,
    );
    nix::unistd::mkfifo(&root.path().join("busy"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    nix::unistd::mkfifo(&root.path().join("go"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    let mut shell = Command::new("/bin/bash");
    shell
        .env("HOME", root.path())
        .env("TMPDIR", root.path())
        .env("YINZ_SOCKET_DIR", root.path())
        .env("YINZ_PANE_ID", "99")
        .env_remove("YINZ_PANE_REF")
        .env_remove("YINZ_AGENT_THEME_REF")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("YINZ_LAUNCHER", env!("CARGO_BIN_EXE_yinz"))
        .env("PROVIDER", &provider)
        .current_dir(root.path());
    shell.args([
        "-c",
        r#"
"$YINZ_LAUNCHER" agent claude --command "$PROVIDER"
printf 'SHELL_BETWEEN'
"$YINZ_LAUNCHER" agent claude --command "$PROVIDER"
"#,
    ]);
    let output = terminal_output(&mut shell);
    assert!(output.status.success(), "{output:?}");
    let launches = events(&output.stdout);
    assert_eq!(launches.len(), 4);
    assert_ne!(launches[0].launch_id, launches[2].launch_id);
    assert_eq!(launches[0].launch_id, launches[1].launch_id);
    assert_eq!(launches[2].launch_id, launches[3].launch_id);
    assert!(String::from_utf8_lossy(&output.stdout)
        .contains("\x1b\\SHELL_BETWEEN\x1b]777;yinz-agent-theme;"));

    for (busy, missing_listener) in [("no", false), ("yes", false), ("yes", true)] {
        let mut shell = Command::new("/bin/bash");
        shell
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .env("YINZ_SOCKET_DIR", root.path())
            .env("YINZ_PANE_ID", "99")
            .env_remove("YINZ_PANE_REF")
            .env_remove("YINZ_AGENT_THEME_REF")
            .env("YINZ_LAUNCHER", env!("CARGO_BIN_EXE_yinz"))
            .env("PROVIDER", &provider)
            .env("STOP", "yes")
            .current_dir(root.path())
            .args([
                "-ic",
                r#"
set -m
"$YINZ_LAUNCHER" agent claude --command "$PROVIDER" &
job=$!
wait "$job"
if [ "$BUSY" = yes ]; then
    bg
    read -r busy < "$HOME/busy"
fi
printf 'LAUNCHER_STOPPED\033[38;2;215;119;87mSHELL_TEXT'
if [ "$BUSY" = yes ]; then
    echo go > "$HOME/go"
    read -r split < "$HOME/busy"
fi
fg >/dev/null 2>&1
"#,
            ]);
        shell.env("BUSY", busy);
        if missing_listener {
            shell.env("YINZ_AGENT_THEME_REF", "abcdef012345");
        }
        let output = terminal_output_with_input(&mut shell, b"terminal-input\n");
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("BEFORE_STOP")
                && stdout.contains("LAUNCHER_STOPPED")
                && stdout.contains("AFTER_RESUME:terminal-input"),
            "{stdout} STDERR: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let launches = events(&output.stdout);
        assert_eq!(launches.len(), 3);
        assert_eq!(launches[0], launches[1]);
        assert!(launches[2].snapshot.is_none());
        let pause = stdout.find("yinz-agent-theme-pause;").unwrap();
        let shell = stdout.find("SHELL_TEXT").unwrap();
        let resume = stdout[shell..].find("yinz-agent-theme;").unwrap() + shell;
        assert!(pause < shell && resume < stdout.find("AFTER_RESUME").unwrap());
        if busy == "yes" {
            use yinz_panes::panes::AnsiCode;
            let prefix = stdout.rfind("\x1b[38;").unwrap();
            let suffix = stdout.find("5;42mTEXT").unwrap();
            assert!(prefix < resume && resume < suffix, "{stdout:?}");
            let pane = replay_terminal(&output.stdout);
            let screen = pane.grid().dump_screen(false);
            assert!(
                screen.contains("SHELL_TEXTTEXTAFTER_RESUME:terminal-input"),
                "{screen:?}"
            );
            let cells = pane.grid().as_character_lines();
            assert!(cells.iter().flatten().any(
                |c| c.character == 'T' && c.styles.foreground == Some(AnsiCode::ColorIndex(42))
            ));
        }
    }
}

#[test]
fn signals_sent_to_launcher_reach_the_provider_and_end_the_palette() {
    use std::os::unix::process::ExitStatusExt;
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &executable,
        r#"
if [ "$1" = --version ]; then echo '2.1.296 (Claude Code)'; exit; fi
kill -TERM "$PPID"
while :; do read -r line; done
"#,
    );
    let output = terminal_output(&mut provider_command(root.path(), &executable, "claude"));
    assert_eq!(output.status.signal(), Some(libc::SIGTERM));
    let launches = events(&output.stdout);
    assert_eq!(launches.len(), 2);
    assert_eq!(launches[0].launch_id, launches[1].launch_id);
    assert!(launches[1].snapshot.is_none());
}

#[test]
fn redirected_stdin_and_spawn_failure_restore_foreground_with_tostop() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &provider,
        r#"
if [ "$1" = --version ]; then echo '2.1.296 (Claude Code)'; exit; fi
printf 'PROVIDER_FOREGROUND'
"#,
    );
    let mut shell = Command::new("/bin/bash");
    shell
        .env("HOME", root.path())
        .env("TMPDIR", root.path())
        .env("YINZ_SOCKET_DIR", root.path())
        .env("YINZ_PANE_ID", "99")
        .env_remove("YINZ_PANE_REF")
        .env_remove("YINZ_AGENT_THEME_REF")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("YINZ_LAUNCHER", env!("CARGO_BIN_EXE_yinz"))
        .env("PROVIDER", &provider)
        .current_dir(root.path())
        .args([
            "-ic",
            r#"
set -m
stty tostop
"$YINZ_LAUNCHER" agent claude --command "$PROVIDER" < /dev/null
"$YINZ_LAUNCHER" agent claude --command "$PROVIDER.missing"
printf 'SHELL_FOREGROUND'
"#,
        ]);
    let output = terminal_output(&mut shell);
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("PROVIDER_FOREGROUND"), "{output:?}");
    assert!(stdout.ends_with("SHELL_FOREGROUND"), "{output:?}");
    let launches = events(&output.stdout);
    assert_eq!(launches.len(), 4, "{output:?}");
    assert!(launches[1].snapshot.is_none());
    assert!(launches[3].snapshot.is_none());
}

#[test]
fn providers_keep_inherited_ignored_signals() {
    let root = tempfile::tempdir().unwrap();
    let provider = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &provider,
        r#"
if [ "$1" = --version ]; then echo '2.1.296 (Claude Code)'; exit; fi
kill -INT $$
printf 'IGNORED_INT'
"#,
    );
    for kind in ["claude", "codex-untracked", "codex"] {
        let mut shell = Command::new("/bin/sh");
        shell
            .env("HOME", root.path())
            .env("TMPDIR", root.path())
            .env("YINZ_SOCKET_DIR", root.path())
            .env("YINZ_PANE_ID", "99")
            .env_remove("YINZ_PANE_REF")
            .env_remove("YINZ_AGENT_THEME_REF")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env("YINZ_LAUNCHER", env!("CARGO_BIN_EXE_yinz"))
            .env("PROVIDER", &provider)
            .env("KIND", kind)
            .current_dir(root.path())
            .args([
                "-c",
                r#"trap '' INT; exec "$YINZ_LAUNCHER" agent "$KIND" --command "$PROVIDER""#,
            ]);
        let output = terminal_output(&mut shell);
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("IGNORED_INT"),
            "{output:?}"
        );
        assert_eq!(events(&output.stdout).len(), 2, "{output:?}");
    }
}

#[test]
fn local_theme_repaints_while_idle_and_keeps_split_csi_intact_through_dedicated_stop() {
    check_local_theme_delivery(false, false);
    check_local_theme_delivery(true, false);
    check_local_theme_delivery(false, true);
}

fn check_local_theme_delivery(legacy: bool, listener_failed: bool) {
    use nix::poll::{poll, PollFd, PollFlags};
    use std::os::fd::AsFd;
    use std::sync::Arc;
    use yinz_bus::os_input_output::{SupervisorThemeHooks, TerminalSupervision};
    use yinz_runtime::{PathInputs, RuntimeContext, RuntimePaths};
    use yinz_types::internal_ids::{HostId, ProcessId, TerminalId};
    let root = tempfile::tempdir().unwrap();
    nix::unistd::mkfifo(&root.path().join("gate"), nix::sys::stat::Mode::S_IRWXU).unwrap();
    let executable = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &executable,
        r#"
if [ "$1" = --version ]; then
    read -r ready < "$HOME/gate"
    echo '2.1.296 (Claude Code)'
    exit
fi
printf '\033[38;'
echo ready > "$HOME/gate"
kill -STOP $$
read -r finish
printf '5;42mTEXT'
"#,
    );
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut attrs = nix::sys::termios::tcgetattr(&pty.slave).unwrap();
    nix::sys::termios::cfmakeraw(&mut attrs);
    nix::sys::termios::tcsetattr(&pty.slave, nix::sys::termios::SetArg::TCSANOW, &attrs).unwrap();
    let mut master = std::fs::File::from(pty.master);
    let mut command = provider_command(root.path(), &executable, "claude");
    if listener_failed {
        // The new session leader has a supervisor PID but no named socket.
        command.env("YINZ_AGENT_THEME_HOST_PID", std::process::id().to_string());
    }
    if legacy {
        // A v2 supervisor accepts a start and cannot return a resolution.
        command.env("YINZ_AGENT_THEME_REF", "abcdef012345");
    }
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command
        .stdin(std::fs::File::from(pty.slave.try_clone().unwrap()))
        .stdout(std::fs::File::from(pty.slave))
        .spawn()
        .unwrap();
    drop(command);
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\x1b[38;") {
        let mut byte = [0];
        master.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
    }
    let mut status = 0;
    let pid = child.id() as i32;
    assert_eq!(
        unsafe { libc::waitpid(pid, &mut status, libc::WUNTRACED) },
        pid
    );
    assert!(libc::WIFSTOPPED(status));
    assert_eq!(unsafe { libc::kill(pid, libc::SIGCONT) }, 0);
    let mut inputs = PathInputs::for_root(root.path());
    inputs.socket_dir = Some(root.path().to_owned());
    let paths = Arc::new(RuntimePaths::resolve(&inputs).unwrap());
    let server = yinz_server_os::get_server_os_input().unwrap();
    server.set_runtime_context(Arc::new(RuntimeContext::new(
        paths.clone(),
        HostId::new("test"),
    )));
    let id = TerminalId::new(99);
    let start = events(&bytes).remove(0);
    server.retain_agent_theme(id, start.clone()).unwrap();
    let mut fds = [PollFd::new(master.as_fd(), PollFlags::POLLIN)];
    let deadline = std::time::Instant::now() + yinz_test_support::default_timeout();
    loop {
        // Exercise the normal polling cadence. No application byte or marker
        // should be readable before we tell the provider to complete its CSI.
        assert_eq!(poll(&mut fds, 100u16).unwrap(), 0);
        if let Some(Some(reply)) = server.poll_agent_theme(id, Some(ProcessId::new(child.id()))) {
            assert_eq!(reply.launch_id, start.launch_id);
            assert_eq!(reply.snapshot.unwrap().theme, "dark");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "missing idle palette");
    }
    master.write_all(b"finish\n").unwrap();
    if let Err(error) = master.read_to_end(&mut bytes) {
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
    }
    assert!(child.wait_with_output().unwrap().status.success());
    let stdout = String::from_utf8_lossy(&bytes);
    assert!(stdout.contains("\x1b[38;5;42mTEXT\x1b]777;"), "{stdout}");
    assert_eq!(events(&bytes).len(), 2);
    assert_eq!(
        stdout.contains("yinz-agent-theme-resolved;"),
        !legacy && !listener_failed
    );
    assert!(std::fs::read_dir(paths.socket_dir().join("pty"))
        .unwrap()
        .next()
        .is_none());
}

#[test]
fn silent_supervisor_does_not_hold_up_theme_exit_or_change_status() {
    use std::time::Duration;
    use yinz_process::pty_host::protocol::{read_msg, ServerToHostMsg};
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("cv1/pty");
    std::fs::create_dir_all(&dir).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(dir.join("abcdef012345.sock")).unwrap();
    let executable = root.path().join("provider");
    yinz_test_support::write_warm_script(
        &executable,
        r#"
if [ "$1" = --version ]; then exec /bin/sleep 60; fi
printf READY
read -r finish
exit 42
"#,
    );
    let pty = nix::pty::openpty(None, None).unwrap();
    let mut attrs = nix::sys::termios::tcgetattr(&pty.slave).unwrap();
    nix::sys::termios::cfmakeraw(&mut attrs);
    nix::sys::termios::tcsetattr(&pty.slave, nix::sys::termios::SetArg::TCSANOW, &attrs).unwrap();
    let mut master = std::fs::File::from(pty.master);
    let child = provider_command(root.path(), &executable, "claude")
        .env("YINZ_AGENT_THEME_REF", "abcdef012345")
        .stdin(std::fs::File::from(pty.slave.try_clone().unwrap()))
        .stdout(std::fs::File::from(pty.slave))
        .spawn()
        .unwrap();
    let (mut silent, _) = listener.accept().unwrap();
    let Some(ServerToHostMsg::AgentTheme(start)) = read_msg(&mut silent).unwrap() else {
        panic!("missing start")
    };
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"READY") {
        let mut byte = [0];
        master.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || tx.send(child.wait_with_output().unwrap()).unwrap());
    master.write_all(b"finish\n").unwrap();
    // Neither the open start socket nor the unread end request can cost the
    // old one-second acknowledgement timeout.
    assert_eq!(
        rx.recv_timeout(Duration::from_millis(800))
            .unwrap()
            .status
            .code(),
        Some(42)
    );
    waiter.join().unwrap();
    let (mut end, _) = listener.accept().unwrap();
    let Some(ServerToHostMsg::AgentTheme(end)) = read_msg(&mut end).unwrap() else {
        panic!("missing end")
    };
    assert_eq!(start.launch_id, end.launch_id);
    assert!(end.snapshot.is_none());
    if let Err(error) = master.read_to_end(&mut bytes) {
        assert_eq!(error.raw_os_error(), Some(libc::EIO));
    }
    assert_eq!(events(&bytes), [start, end]);
}
