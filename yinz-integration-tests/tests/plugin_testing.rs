#![forbid(unsafe_code)]

use std::{collections::BTreeSet, path::Path};

fn installed_builtins() -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    yinz_runtime::builtin_generation::install(data.path()).unwrap();
    data
}

#[path = "unit/builtin_sessions/mod.rs"]
mod native;
fn stale_install(tag: &str) -> tempfile::TempDir {
    let data = installed_builtins();
    let dir = data.path().join("plugins/builtins");
    let files = [
        dir.join(format!("{tag}.scm")),
        dir.join(format!("{tag}.integration.test.scm")),
        dir.join("unrelated"),
    ];
    for file in &files {
        assert!(!file.try_exists().unwrap());
        std::fs::write(file, "(invalid").unwrap();
    }
    yinz_runtime::builtin_generation::install(data.path()).unwrap();
    for file in files {
        assert_eq!(std::fs::read_to_string(file).unwrap(), "(invalid");
    }
    data
}

macro_rules! builtin_cases {
    ($($run:ident => $tag:literal, $clean:ident $(, $stale:ident)?;)+) => {
        const CASE_TAGS: &[&str] = &[$($tag),+];
        $(
            #[test]
            fn $clean() {
                native::$run(installed_builtins().path());
            }
            $(
                #[test]
                fn $stale() {
                    native::$run(stale_install($tag).path());
                }
            )?
        )+
    };
}

builtin_cases! {
    compact_bar => "compact-bar", installed_builtin_compact_bar, installed_builtin_compact_bar_stale;
    tab_bar => "tab-bar", installed_builtin_tab_bar, installed_builtin_tab_bar_stale;
    status_bar => "status-bar", installed_builtin_status_bar, installed_builtin_status_bar_stale;
    context_menu => "context-menu", installed_builtin_context_menu;
    link => "link", installed_builtin_link, installed_builtin_link_stale;
    multiple_select => "multiple-select", installed_builtin_multiple_select, installed_builtin_multiple_select_stale;
    file_finder => "file-finder", installed_builtin_file_finder, installed_builtin_file_finder_stale;
    new_agent => "new-agent", installed_builtin_new_agent, installed_builtin_new_agent_stale;
    project_store => "project-store", installed_builtin_project_store, installed_builtin_project_store_stale;
    agent_policy => "agent-policy", installed_builtin_agent_policy, installed_builtin_agent_policy_stale;
    agent_exit => "agent-exit", installed_builtin_agent_exit, installed_builtin_agent_exit_stale;
    quit_confirmation => "quit-confirmation", installed_builtin_quit_confirmation, installed_builtin_quit_confirmation_stale;
    session_palette => "session-palette", installed_builtin_session_palette, installed_builtin_session_palette_stale;
    layout_palette => "layout-palette", installed_builtin_layout_palette, installed_builtin_layout_palette_stale;
    plugin_palette => "plugin-palette", installed_builtin_plugin_palette, installed_builtin_plugin_palette_stale;
    configuration_palette => "configuration-palette", installed_builtin_configuration_palette, installed_builtin_configuration_palette_stale;
    configuration => "configuration", installed_builtin_configuration, installed_builtin_configuration_stale;
    shared_test => "shared-test", installed_builtin_shared_test;
    strider => "strider", installed_builtin_strider, installed_builtin_strider_stale;
}

fn validate_inventory(data: &Path, cases: &[&str]) -> Result<(), String> {
    let required: BTreeSet<_> = yinz_builtin_registry::BUILTIN_PLUGIN_NAMES
        .iter()
        .copied()
        // host-command has no installed files. The host_command_* tests in headless_plugins.rs
        // run it in a session.
        .filter(|name| !matches!(*name, "web" | "agent-service" | "host-command"))
        .collect();
    let registered: BTreeSet<_> = cases.iter().copied().collect();
    if registered.len() != cases.len() || registered != required {
        return Err(format!("expected {required:?}, got {cases:?}"));
    }
    fn check(dir: &Path) -> Result<(), String> {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                check(&path)?
            } else if matches!(
                path.extension().and_then(|ext| ext.to_str()),
                Some("scm" | "ss" | "sld")
            ) {
                return Err(format!("unexpected source {path:?}"));
            }
        }
        Ok(())
    }
    check(&data.join("plugins/builtins"))
}

#[test]
fn builtin_inventory_matches_registry() {
    validate_inventory(installed_builtins().path(), CASE_TAGS).unwrap();
}

#[test]
fn builtin_inventory_rejects_invalid_cases_and_sources() {
    let data = installed_builtins();
    assert!(validate_inventory(data.path(), &CASE_TAGS[1..]).is_err());
    for extra in [CASE_TAGS[0], "unknown"] {
        let mut cases = CASE_TAGS.to_vec();
        cases.push(extra);
        assert!(validate_inventory(data.path(), &cases).is_err());
    }
    for ext in ["scm", "ss", "sld"] {
        let path = data
            .path()
            .join(format!("plugins/builtins/web/stale.integration.test.{ext}"));
        std::fs::write(&path, "").unwrap();
        assert!(validate_inventory(data.path(), CASE_TAGS).is_err());
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn installed_native_failure_reaps_server() {
    let data = installed_builtins();
    let mut session = yinz_server::plugin_testing::BuiltinSession::new(data.path(), &[]).unwrap();
    let diagnostics = session.diagnostics();
    let error = session
        .call(
            "fixture",
            serde_json::json!({"files":{},"commands":{"bad":"exit 1"}}),
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("RunCommands"));
    session.shutdown().unwrap();
    assert_server_gone(&diagnostics);

    let mut session = yinz_server::plugin_testing::BuiltinSession::new(data.path(), &[]).unwrap();
    session.call("start", serde_json::json!({})).unwrap();
    let diagnostics = session.diagnostics();
    for path in ["./guest.scm", "yinz:unknown", "git:repo"] {
        assert!(session
            .call("load", serde_json::json!({"path":path}))
            .is_err());
    }
    drop(session);
    assert_server_gone(&diagnostics);
}

fn assert_server_gone(output: &str) {
    let pid = output
        .split("owned server pid: ")
        .nth(1)
        .unwrap_or_else(|| panic!("owned server diagnostic missing from full output:\n{output}"))
        .lines()
        .next()
        .unwrap();
    assert!(
        !std::process::Command::new("/bin/sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "test-server", pid])
            .status()
            .unwrap()
            .success(),
        "owned server {pid} still exists"
    );
}

fn table_config(root: &std::path::Path) -> String {
    let table = yinz_integration_tests::test_env::stage_example(root, "palette-table");
    format!(
        r#"load_plugins clear-defaults=true {{ "file:{}" {{ shared true; }}; }}
keybinds {{ normal {{ bind "Ctrl Alt p" {{ ToggleCommandPalette; }}; }}; }}"#,
        table.display()
    )
}

#[test]
fn external_fixture_palette_table_wraps_and_opens_original_action() {
    use yinz_integration_tests::{keys, TestRunner, TERMINAL_SIZE};
    let root = tempfile::tempdir().unwrap();
    let mut size = TERMINAL_SIZE;
    size.rows = 35;
    size.cols = 100;
    let mut session = TestRunner::new(size)
        .with_config(&table_config(root.path()))
        .start();
    session.expect_pty_spawn().output(b"SHELL READY");
    session.wait_until("shell ready", |grid| grid.contains("SHELL READY"));
    session.send_stdin(b"\x1b[112;7u");
    session.send_stdin(b"Table example");
    session.wait_until("table provider", |grid| grid.contains("Open table example"));
    session.send_stdin(&keys::ENTER);
    session.wait_until("wrapped table", |grid| {
        ["Subject", "Submitter", "Unicode 雪", "…", "Jump to number"]
            .iter()
            .all(|text| grid.contains(text))
    });
    session.send_stdin(&keys::ENTER);
    session.wait_until("original action", |grid| {
        grid.contains("Opened the original table action.")
    });
    session.send_stdin(&keys::ESC);
    session.wait_until("back to table", |grid| grid.contains("Jump to number"));
    session.send_stdin(b"\x1b[B\r");
    session.wait_until("full width action", |grid| {
        grid.contains("An ordinary full-width action in a table view.")
    });
    session.quit();
}

#[cfg(unix)]
mod external_sessions {
    use nix::{errno::Errno, sys::signal::killpg, unistd::Pid};
    use serde_json::Value;
    use std::process::{Command, Stdio};
    use std::{fs, path::Path, time::Instant};
    struct Session(tempfile::TempDir);
    impl Session {
        fn command(&self) -> Command {
            let mut cmd = Command::new(std::env::var_os("YINZ_TEST_WORKER_BINARY").unwrap());
            let dir = self.0.path();
            cmd.arg("--data-dir")
                .arg(dir.join("data"))
                .arg("--config")
                .arg(dir.join("config.kdl"))
                .env("SHELL", "/bin/sh")
                .env("PS1", "SHELL READY> ")
                .stdin(Stdio::null());
            for key in [
                "HOME",
                "TMPDIR",
                "YINZ_SOCKET_DIR",
                "XDG_CACHE_HOME",
                "XDG_CONFIG_HOME",
                "XDG_DATA_HOME",
            ] {
                cmd.env(key, dir);
            }
            for key in ["YINZ", "YINZ_SESSION_NAME", "YINZ_PANE_ID", "YINZ_PANE_REF"] {
                cmd.env_remove(key);
            }
            cmd
        }
        fn run(&self, args: &[&str]) -> String {
            let mut child = self
                .command()
                .args(args)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
            while child.try_wait().unwrap().is_none() {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    panic!("{args:?} timeout {:?}", child.wait_with_output());
                }
                std::thread::yield_now();
            }
            let result = child.wait_with_output().unwrap();
            assert!(result.status.success(), "{result:?}");
            String::from_utf8(result.stdout).unwrap()
        }
    }
    impl Drop for Session {
        fn drop(&mut self) {
            let result = self.command().args(["kill-session", "rpc"]).output();
            if !matches!(&result, Ok(output) if output.status.success()) {
                if std::thread::panicking() {
                    eprintln!("kill-session failed: {result:?}");
                } else {
                    panic!("kill-session failed: {result:?}");
                }
            }
        }
    }
    impl Session {
        fn start(&self) {
            let dir = self.0.path();
            std::fs::write(
                dir.join("layout.kdl"),
                "layout { pane command=\"/bin/sh\"; }\n",
            )
            .unwrap();
            self.run(&[
                "--layout",
                dir.join("layout.kdl").to_str().unwrap(),
                "attach",
                "--create-background",
                "rpc",
            ]);
        }
        fn plugins(&self, op: &str, target: &str) -> Value {
            let result = self.run(&["--session", "rpc", "plugins", op, target, "--json"]);
            serde_json::from_str(&result).unwrap()
        }
        fn wait(&self, id: &Value, state: &str) {
            let deadline = Instant::now() + yinz_integration_tests::default_timeout();
            loop {
                let list = self.plugins("list", "--running");
                let status = list["plugins"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["id"] == *id)
                    .unwrap();
                if status["state"] == state {
                    return;
                }
                assert!(Instant::now() < deadline, "{status}");
            }
        }
    }

    fn processes(site: &Path) -> (Pid, Pid) {
        let log = fs::read_to_string(site.join("calls")).unwrap();
        let (runner, server) = log
            .lines()
            .find_map(|line| line.strip_prefix("process "))
            .unwrap()
            .split_once(' ')
            .unwrap();
        let runner = Pid::from_raw(runner.parse().unwrap());
        let server = Pid::from_raw(server.parse().unwrap());
        assert!(runner.as_raw() > 1 && server.as_raw() > 1);
        assert_eq!(killpg(runner, None), Ok(()));
        assert_eq!(nix::sys::signal::kill(server, None), Ok(()));
        (runner, server)
    }

    fn retired_group(pid: Pid) {
        let deadline = Instant::now() + yinz_integration_tests::default_timeout();
        while killpg(pid, None) != Err(Errno::ESRCH) {
            assert!(Instant::now() < deadline, "still running: {pid}");
            std::thread::yield_now();
        }
    }

    fn retired_workers(dir: &Path) {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if !path
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("worker-")
            {
                continue;
            }
            let log = fs::read_to_string(path).unwrap();
            let (name, pid) = log
                .lines()
                .next()
                .unwrap()
                .strip_prefix("worker ")
                .unwrap()
                .split_once(' ')
                .unwrap();
            names.push(name.to_owned());
            let pid = Pid::from_raw(pid.parse().unwrap());
            assert!(pid.as_raw() > 1);
            retired_group(pid);
        }
        names.sort();
        assert_eq!(names, ["first", "first", "second", "second"]);
    }

    #[test]
    fn external_fixture_real_session_worker_reload_crash_and_timeout() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        fs::write(
            dir.join("config.kdl"),
            "load_plugins clear-defaults=true {}\ndetachable_panes false\n",
        )
        .unwrap();
        session.start();
        let site = dir.join("literal %2C #雪");
        fs::create_dir(&site).unwrap();
        let binary = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
        yinz_test_support::copy_executable(Path::new(&binary), &site.join("peer"));
        let manifest = site.join("plugin.kdl");
        let url = url::Url::from_file_path(&manifest).unwrap();
        let write = |mode: &str, workers: &str| {
            fs::write(
                &manifest,
                format!(
                    "runner \"exec\"\ncommand \"./peer\" \"manifest-{mode}\" \"demo\"\n{workers}\n"
                ),
            )
            .unwrap();
        };
        let roster = r#"workers "first" "second""#;
        fs::write(site.join("names.json"), r#"["first","second"]"#).unwrap();
        write("names-workers", roster);
        let started = session.plugins("start", url.as_str());
        let id = &started["plugins"][0]["id"];
        let target = format!("plugin_{}", id.as_u64().unwrap());
        session.wait(id, "running");
        assert!(fs::read_to_string(site.join("calls"))
            .unwrap()
            .lines()
            .any(|line| line == "names"));
        write("workers-load-crash", roster);
        assert_eq!(session.plugins("reload", &target)["plugins"][0]["id"], *id);
        session.wait(id, "failed");
        retired_workers(&site);
        write("providers", "");
        session.plugins("reload", &target);
        session.wait(id, "running");
        let log = fs::read_to_string(site.join("calls")).unwrap();
        assert!(
            log.contains("project denied:") && log.contains("requires 'RunCommands'"),
            "{log}"
        );
        write("hang", "");
        session.plugins("reload", &target);
        session.wait(id, "running");
        let (runner, _) = processes(&site);
        assert_eq!(
            session.plugins("stop", &target)["plugins"][0]["state"],
            "stopped"
        );
        // The stopped state can precede completion of the runner's unload.
        retired_group(runner);
        let log = fs::read_to_string(site.join("calls")).unwrap();
        let marker = format!("hanging unload {runner}");
        assert!(log.lines().any(|line| line == marker), "{log}");
    }

    use yinz_ipc::ipc::{ClientToServerMsg as Client, IpcSenderWithContext};

    fn attach(session: &Session) -> (IpcSenderWithContext<Client>, impl FnMut(&[&str]) + use<>) {
        use std::{io::Write, sync::Mutex};
        use yinz_integration_tests::{client_screen::ClientScreen, TERMINAL_SIZE};
        use yinz_ipc::{consts::ipc_connect, ipc::ServerToClientMsg as Server};
        use yinz_types::input::cli_assets::CliAssets;

        let dir = session.0.path();
        session.start();
        let socket = dir
            .join(yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR.as_str())
            .join("rpc");
        let mut sender = IpcSenderWithContext::<Client>::new(ipc_connect(&socket).unwrap());
        let mut receiver = sender.get_receiver::<Server>().unwrap();
        sender
            .send_client_msg(Client::AttachClient {
                cli_assets: CliAssets {
                    terminal_window_size: TERMINAL_SIZE,
                    config_file_path: Some(dir.join("config.kdl")),
                    ..Default::default()
                },
                tab_number_to_focus: None,
                pane_to_focus: None,
            })
            .unwrap();
        let screen = ClientScreen::new(Mutex::new(TERMINAL_SIZE).into());
        let mut wait = move |needles: &[&str]| {
            let deadline = Instant::now() + yinz_integration_tests::default_timeout();
            loop {
                let Some((message, _)) = receiver.recv_server_msg_until(deadline).msg() else {
                    panic!("waiting for {needles:?}: {:?}", screen.snapshot().lines());
                };
                if let Server::Render { content } = message {
                    screen.writer().write_all(content.as_bytes()).unwrap();
                    let grid = screen.snapshot();
                    if needles.iter().all(|text| grid.contains(text)) {
                        return;
                    }
                }
            }
        };
        // Attachment is queued separately from key routing.
        wait(&["SHELL READY>"]);
        (sender, wait)
    }

    #[test]
    fn external_fixture_real_session_palette() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        fs::write(dir.join("config.kdl"), super::table_config(dir)).unwrap();
        let (mut sender, mut wait) = attach(&session);
        let mut key = |name: &str, bytes: &[u8]| {
            sender
                .send_client_msg(Client::Key {
                    key: name.parse().unwrap(),
                    raw_bytes: bytes.to_vec(),
                    is_kitty_keyboard_protocol: false,
                })
                .unwrap();
        };
        key("Ctrl Alt p", b"\x1b\x10");
        wait(&["Do · Project:"]);
        for ch in "tableex".chars() {
            key(&ch.to_string(), &[ch as u8]);
        }
        wait(&["tableex", "Open table example"]);
        key("Enter", b"\r");
        wait(&["Jump to number"]);
        key("Enter", b"\r");
        wait(&["Opened the original table action."]);
    }

    #[test]
    fn external_fixture_real_session_keyboard_and_assertion_cleanup() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        let site = dir.join("keyboard");
        fs::create_dir(&site).unwrap();
        let binary = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
        yinz_test_support::copy_executable(Path::new(&binary), &site.join("peer"));
        fs::write(
            site.join("plugin.kdl"),
            "runner \"exec\"\ncommand \"./peer\" \"manifest-keyboard\" \"demo\"\npane\n",
        )
        .unwrap();
        fs::write(
            dir.join("config.kdl"),
            "load_plugins clear-defaults=true {}\ndetachable_panes false\n",
        )
        .unwrap();
        let (_sender, mut wait) = attach(&session);
        session.run(&[
            "--session",
            "rpc",
            "action",
            "launch-plugin",
            &format!("file:{}", site.display()),
        ]);
        wait(&["size demo;"]);
        session.run(&["--session", "rpc", "action", "send-keys", "x"]);
        let deadline = Instant::now() + yinz_integration_tests::default_timeout();
        let log = loop {
            let log = fs::read_to_string(site.join("calls")).unwrap();
            if log.contains("\"Char\":\"x\"") {
                break log;
            }
            assert!(Instant::now() < deadline, "missing key event: {log}");
            std::thread::yield_now();
        };
        let (runner, server) = processes(&site);
        let failure = std::panic::catch_unwind(move || {
            let _session = session;
            assert!(log.contains("missing key"), "controlled keyboard assertion");
        })
        .unwrap_err();
        assert_eq!(
            failure.downcast_ref::<&str>(),
            Some(&"controlled keyboard assertion")
        );
        retired_group(runner);
        let deadline = Instant::now() + yinz_integration_tests::default_timeout();
        while nix::sys::signal::kill(server, None) != Err(Errno::ESRCH) {
            assert!(
                Instant::now() < deadline,
                "server {server} survived failure"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    fn external_fixture_real_session_provider_events() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        let stage =
            |kind| yinz_test_support::stage_sdk_peer(dir, kind, r#"permissions "RunCommands""#);
        let observer = stage("fixture-agent");
        let secondary = stage("secondary-agent");
        fs::write(
            dir.join("config.kdl"),
            format!(
                r#"plugins {{
    observer location="file:{}" {{ shared true; }}
    secondary location="file:{}" {{ shared true; }}
}}
load_plugins clear-defaults=true {{ "observer"; }}
detachable_panes false
"#,
                observer.display(),
                secondary.display()
            ),
        )
        .unwrap();
        session.start();
        let wait = |marker: &str| {
            let deadline = Instant::now() + yinz_integration_tests::default_timeout();
            while !observer.join(marker).exists() {
                assert!(
                    Instant::now() < deadline,
                    "missing {marker}: {}",
                    session.plugins("list", "--running")
                );
                std::thread::yield_now();
            }
        };
        wait("ready");
        let started = session.plugins("start", "secondary");
        let id = started["plugins"][0]["id"].as_u64().unwrap();
        wait("added");
        session.plugins("stop", &format!("plugin_{id}"));
        wait("removed");
    }

    #[test]
    fn external_fixture_real_session_rpc() {
        let session = Session(tempfile::tempdir().unwrap());
        let dir = session.0.path();
        let caller = yinz_test_support::stage_sdk_peer(
            dir,
            "caller",
            r#"permissions "ReadCliPipes" "MessageAndLaunchOtherPlugins""#,
        );
        let service = yinz_test_support::stage_sdk_peer(
            dir,
            "service",
            r#"permissions "PluginData" "MessageAndLaunchOtherPlugins""#,
        );
        std::fs::write(
            dir.join("config.kdl"),
            format!(
                r#"plugins {{
        caller location="file:{}" {{ shared true; }}
        service location="file:{}" {{ shared true; }}
    }}
    load_plugins clear-defaults=true {{ "service"; "caller"; }}
    detachable_panes false
"#,
                caller.display(),
                service.display()
            ),
        )
        .unwrap();
        session.start();
        let echo = |payload: &str| -> serde_json::Value {
            let response = session.run(&[
                "--session",
                "rpc",
                "action",
                "pipe",
                "--plugin",
                "caller",
                "--name",
                "echo",
                "--",
                payload,
            ]);
            serde_json::from_str(&response).unwrap_or_else(|e| panic!("{e}: {response}"))
        };
        let result = echo("hello");
        assert!(result["caller"].is_number(), "{result}");
        let reply = &result["reply"]["Ok"];
        assert_eq!(reply["source"], result["caller"]);
        assert_eq!(reply["echo"], "hello");
        assert_eq!(reply["rows"], serde_json::json!([[{"Text":"hello"}]]));
        let service = &result["service"];
        assert_ne!(service, &result["caller"]);
        let target = format!("plugin_{}", service.as_u64().unwrap());
        session.plugins("reload", &target);
        session.wait(service, "running");
        assert_eq!(echo("read")["reply"]["Ok"]["rows"], reply["rows"]);
        assert_eq!(echo("fail")["reply"]["Err"], "fixture RPC failure");
        assert_eq!(echo("large")["reply"]["Err"], "reply exceeds 32 KiB");
    }
}

#[test]
fn external_fixture_forms_markdown_and_keyboard() {
    use yinz_integration_tests::{LayoutInfo, TestRunner, TERMINAL_SIZE};
    let root = tempfile::tempdir().unwrap();
    let plugin = yinz_integration_tests::test_env::stage_example(root.path(), "forms");
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_config("load_plugins clear-defaults=true {}")
        .with_layout(LayoutInfo::Stringified(format!(
            "layout {{ pane {{ plugin location=\"file:{}\"; }}; }}",
            plugin.display()
        )))
        .start();
    session.wait_until("Markdown field label", |grid| grid.contains("Name"));
    session.send_stdin(b"Z");
    session.send_stdin(b"\x1b[200~oe\x1b[201~");
    session.wait_until("form input", |grid| grid.contains("Zoe"));
    session.quit();
}
