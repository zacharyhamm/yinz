#![forbid(unsafe_code)]
#![cfg(unix)]
use yinz_integration_tests::{LayoutInfo, TestRunner, TERMINAL_SIZE};

#[test]
fn queued_rerun_on_the_same_host() {
    queued_rerun("alpha");
}

#[test]
fn queued_rerun_on_another_host() {
    queued_rerun("beta");
}

fn queued_rerun(next: &str) {
    let dir = tempfile::tempdir().unwrap();
    let plugin = yinz_test_support::stage_sdk_peer(
        dir.path(),
        next,
        r#"pane
permissions "RunCommands" "ReadApplicationState" "WriteToStdin" "MessageAndLaunchOtherPlugins""#,
    );
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config_dir(dir.path().to_owned())
        .with_config("load_plugins clear-defaults=true { \"yinz:agent-service\"; }")
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ tab {{ pane {{ plugin location=\"file:{}\"; }}; }}; }}",
            plugin.display()
        )))
        .start();
    let pane = yinz.expect_pty_spawn();
    pane.run_foreground(&["claude"]);
    yinz.wait_until(
        "the service saw the foreground agent and the observer queued the replacement",
        |grid| grid.contains("queued replacement"),
    );
    pane.exit(Some(0));
    pane.wait_for_stdin("replacement started", |bytes| bytes.ends_with(b"replaced"));
    yinz.wait_until(
        "the replacement has the same checkout and no old agent",
        |grid| grid.contains("fresh checkout"),
    );
    assert_eq!(pane.run_command().target.display().as_deref(), Some(next));
    let marker = format!("test plugin request {} ", yinz.session_name());
    yinz.quit();

    // Initial discovery can probe /same before the remote host is known.
    // From the queue request through shutdown neither remote rerun needs jobs or notices.
    let log = std::fs::read_to_string(yinz_integration_tests::test_env::log_file_path()).unwrap();
    let requests: Vec<_> = log
        .lines()
        .filter_map(|line| line.split_once(&marker).map(|(_, kind)| kind.trim()))
        .skip_while(|kind| *kind != "RunCommandInPane")
        .collect();
    assert!(
        requests.contains(&"MessageToPlugin"),
        "missing rerun trace: {requests:?}"
    );
    for kind in ["RunCommand", "WebRequest", "Notify"] {
        assert_eq!(requests.iter().filter(|&&k| k == kind).count(), 0, "{kind}");
    }
}
