use super::*;
use std::time::Duration;

/// Clap's complete command tree requires more stack than a default test thread.
fn with_stack(test: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(test)
        .unwrap()
        .join()
        .unwrap();
}

fn terminal(args: &[&str]) -> (TerminalArgs, CliArgs) {
    use clap::Parser;
    let opts = CliArgs::try_parse_from(args).unwrap();
    let Some(yinz_cli::args::Command::Terminal(terminal)) = opts.command.clone() else {
        panic!("{args:?} did not parse as terminal");
    };
    (terminal, opts)
}

#[test]
fn local_overrides_are_refused_before_any_ssh() {
    with_stack(|| {
        for args in [
            vec![
                "yinz",
                "terminal",
                "--remote",
                "box",
                "demo",
                "--working-directory",
                "/tmp",
            ],
            vec![
                "yinz",
                "--data-dir",
                "/tmp/data",
                "terminal",
                "--remote",
                "box",
                "demo",
            ],
            vec![
                "yinz", "--layout", "compact", "terminal", "--remote", "box", "demo",
            ],
            vec![
                "yinz",
                "--session",
                "other",
                "terminal",
                "--remote",
                "box",
                "demo",
            ],
            vec![
                "yinz",
                "--max-panes",
                "3",
                "terminal",
                "--remote",
                "box",
                "demo",
            ],
        ] {
            let (terminal, opts) = terminal(&args);
            let error = validate(&terminal, &opts, "box").unwrap_err();
            assert_eq!(error.to_string(), LOCAL_OVERRIDES, "{args:?}");
        }
    });
}

#[test]
fn create_needs_a_session_and_names_and_hosts_are_validated() {
    with_stack(|| {
        let (args, opts) = terminal(&["yinz", "terminal", "--remote", "box", "--create"]);
        assert_eq!(
            validate(&args, &opts, "box").unwrap_err().to_string(),
            "yinz terminal --remote with --create requires a session name"
        );
        let (args, opts) = terminal(&["yinz", "terminal", "--remote", "box", "bad/name"]);
        assert!(validate(&args, &opts, "box").is_err());
        let (args, opts) = terminal(&["yinz", "terminal", "--remote=-oProxyCommand=x", "demo"]);
        assert!(validate(&args, &opts, "-oProxyCommand=x").is_err());
        for args in [
            vec!["yinz", "terminal", "--remote", "box", "demo"],
            vec![
                "yinz", "terminal", "--remote", "user@box", "demo", "--create",
            ],
            vec!["yinz", "--remote", "box", "terminal"],
        ] {
            let (terminal, opts) = terminal(&args);
            let host = opts.remote.clone().unwrap();
            validate(&terminal, &opts, &host).unwrap();
        }
    });
}

#[test]
fn named_sessions_map_to_attach_or_create_without_discovery() {
    let cancelled = AtomicBool::new(false);
    let env = Default::default();
    // An expired discovery deadline proves no SSH runs for a named session.
    let past = Instant::now();
    assert_eq!(
        target("box", Some("demo"), false, &cancelled, past, &env).unwrap(),
        RemoteTarget::Attach("demo".into())
    );
    assert_eq!(
        target("box", Some("demo"), true, &cancelled, past, &env).unwrap(),
        RemoteTarget::Create("demo".into())
    );
    let error = target("box", None, false, &cancelled, past, &env).unwrap_err();
    assert!(
        format!("{error:#}").contains("Remote attachment deadline expired"),
        "{error:#}"
    );
}

#[test]
fn discovery_and_bootstrap_share_one_budget_within_a_bounded_run() {
    let now = Instant::now();
    let (discovery, bootstrap) = connect_deadlines(now, None);
    assert_eq!(bootstrap, now + remote_sessions::CONNECT_BUDGET);
    assert_eq!(discovery, now + remote_sessions::DISCOVERY_BUDGET);
    assert!(discovery <= bootstrap);
    let (discovery, bootstrap) = connect_deadlines(now, Some(now + Duration::from_secs(5)));
    assert_eq!(bootstrap, now + Duration::from_secs(5));
    assert_eq!(discovery, bootstrap);
    let (_, bootstrap) = connect_deadlines(now, Some(now + Duration::from_secs(600)));
    assert_eq!(bootstrap, now + remote_sessions::CONNECT_BUDGET);
}

#[test]
fn discovery_messages_name_the_native_command() {
    assert_eq!(
        no_sessions("box").to_string(),
        "No yinz sessions found on box. Create one with `yinz terminal --remote box --create NAME`."
    );
    let row = |name: &str| yinz_cli::session_picker::PickerRow {
        label: format!("box / {name}"),
        destination: Some(yinz_cli::session_picker::Destination::Remote {
            host: "box".into(),
            name: name.into(),
        }),
        age: Duration::ZERO,
        listing: yinz_cli::sessions::SessionListing::Running,
        current: false,
        status: None,
    };
    assert_eq!(
        choose_session("box", &[row("one"), row("two")]).to_string(),
        "Choose a session on box with `yinz terminal --remote box SESSION`. Sessions on box: one, two"
    );
}

#[test]
fn only_host_key_failures_gain_the_hint() {
    let failed =
        anyhow!("Host key verification failed.").context("run remote session bootstrap on box");
    let hinted = format!("{:#}", with_host_key_hint(failed, "box"));
    assert_eq!(
        hinted,
        "run remote session bootstrap on box: Host key verification failed.\nVerify box's host key by connecting once with `ssh box` in a terminal, then retry."
    );
    let changed = anyhow!("@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@");
    assert!(format!("{:#}", with_host_key_hint(changed, "box")).ends_with("then retry."));
    let denied = anyhow!("Permission denied (publickey).").context("SSH bootstrap on box failed");
    assert_eq!(
        format!("{:#}", with_host_key_hint(denied, "box")),
        "SSH bootstrap on box failed: Permission denied (publickey)."
    );
}
