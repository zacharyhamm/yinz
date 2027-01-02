#![forbid(unsafe_code)]
#![cfg(any(target_os = "linux", target_os = "macos"))]

use nix::{
    errno::Errno,
    sys::signal::killpg,
    unistd::{getpgid, Pid},
};
use std::{
    fs,
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Instant,
};
use yinz_cli::args::CliAction;
use yinz_config::plugin_manifest::{parse_manifest, ManifestProgram};
use yinz_integration_tests::{
    default_timeout, GridSnapshot, LayoutInfo, TestRunner, TestSession, TERMINAL_SIZE,
};
use yinz_test_support::{copy_executable, Watched};
use yinz_types::{
    cli::{PluginResponse, PluginState},
    data::PaneListEntry,
    internal_ids::PluginId,
    pane_id::PaneId,
};

fn stage(root: &Path) {
    let source = include_str!("../../example-plugins/rust-clock/plugin.kdl");
    let path = root.join("plugin.kdl");
    let mut manifest = parse_manifest(&path, source).unwrap();
    let build = manifest.build.take().unwrap();
    assert_eq!(build.program, ManifestProgram::Lookup("cargo".into()));
    assert_eq!(build.args, ["build", "-p", "rust-clock"]);
    let staged = source
        .strip_suffix("build \"cargo\" \"build\" \"-p\" \"rust-clock\"\n")
        .unwrap();
    assert_eq!(parse_manifest(&path, staged).unwrap(), manifest);
    fs::write(path, staged).unwrap();
    let binary = std::env::var_os("YINZ_TEST_RUST_CLOCK").unwrap();
    assert!(Path::new(&binary).is_absolute());
    copy_executable(Path::new(&binary), &root.join("rust-clock"));
}

fn cli(session: &TestSession, operation: &str, target: &str, id: PluginId) -> PluginState {
    let mut child = Command::new(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap())
        .args([
            "--session",
            session.session_name(),
            "plugins",
            operation,
            target,
            "--json",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + default_timeout();
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!(
                "plugins {operation} timed out: {:?}",
                child.wait_with_output()
            );
        }
        thread::yield_now();
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{operation}: {output:?}");
    let response: PluginResponse =
        serde_json::from_slice(&output.stdout).unwrap_or_else(|e| panic!("{e}: {output:?}"));
    assert_eq!(response.plugins.len(), 1, "{output:?}");
    assert_eq!(response.plugins[0].id, id, "{output:?}");
    response.plugins[0].state
}

fn idle(grid: &GridSnapshot) -> Option<(PluginId, Pid)> {
    if !grid.contains("Clock [x] start 1s")
        || !grid.contains("Starts 0 Timer idle")
        || !grid.contains("SHELL READY")
    {
        return None;
    }
    let (_, tail) = grid.text.split_once("Plugin ")?;
    let (id, pid) = tail.split_once(" Runner PID ")?;
    Some((
        id.parse().ok()?,
        Pid::from_raw(pid.split_whitespace().next()?.parse().ok()?),
    ))
}

fn assert_live(group: Pid) {
    assert!(group.as_raw() > 0);
    assert_eq!(getpgid(Some(group)), Ok(group));
    killpg(group, None).unwrap();
}

fn wait_for_retirement(group: Pid) {
    let status = Watched::new(None);
    let deadline = Instant::now() + default_timeout();
    thread::scope(|scope| {
        scope.spawn(|| loop {
            // Signal zero only probes existence. The group can outlive the CLI response.
            let result = killpg(group, None);
            if result.is_err() || Instant::now() >= deadline {
                *status.lock() = Some(result);
                break;
            }
            thread::yield_now();
        });
        assert_eq!(
            status.wait_until("runner group retirement", default_timeout(), |s| *s),
            Err(Errno::ESRCH),
            "group {group}"
        );
    });
}

#[test]
fn rust_clock_manifest_session() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    stage(&root);
    let url = format!("file:{}", root.display());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            r#"layout {{
            pane
            pane focus=true {{ plugin location="{url}"; }}
        }}"#
        )))
        .start();
    // Finish both bounded joins before the staged executable goes away.
    // A shutdown failure must not replace the original assertion.
    let run = catch_unwind(AssertUnwindSafe(|| exercise_clock(&session, &url)));
    let shutdown = catch_unwind(AssertUnwindSafe(|| session.quit()));
    if let Err(error) = run.and(shutdown) {
        resume_unwind(error);
    }
}

fn exercise_clock(session: &TestSession, url: &str) {
    session.expect_pty_spawn().output(b"SHELL READY\r\n");
    let (id, first) = session.wait_for_grid("idle clock and shell", idle);
    assert_live(first);
    session.send_stdin(b"x");
    session.wait_for_grid("x starts countdown", |grid| {
        grid.contains("Starts 1 Timer").then_some(())
    });
    session.wait_for_grid("timer completion and command result", |grid| {
        (grid.contains("Starts 1 Timer done") && grid.contains("Probe ok")).then_some(())
    });

    cli(session, "reload", url, id);
    let (_, second) = session.wait_for_grid("fresh clock after reload", |grid| {
        idle(grid)
            .filter(|&(current, pid)| current == id && pid != first && grid.contains("Probe ok"))
    });
    assert_live(second);
    wait_for_retirement(first);
    assert_eq!(cli(session, "stop", url, id), PluginState::Stopped);
    wait_for_retirement(second);
    session.wait_for_grid("shell remains after clock pane removal", |grid| {
        (grid.contains("SHELL READY")
            && !grid.contains("Clock [x]")
            && !grid.contains("Runner PID"))
        .then_some(())
    });
    let (status, json) = session.run_cli_action_reporting(CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(status, 0, "{json}");
    let panes: Vec<PaneListEntry> = serde_json::from_str(&json).unwrap();
    assert!(
        panes.iter().any(|pane| !pane.pane_info.is_plugin()),
        "{json}"
    );
    assert!(
        panes
            .iter()
            .all(|pane| pane.pane_info.id != PaneId::Plugin(id)),
        "{json}"
    );
}
