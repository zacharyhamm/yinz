use super::*;
use std::os::unix::{fs::MetadataExt, net::UnixListener};
use yinz_ipc::session_ownership::{lock_creation, SessionOwnership};
use yinz_runtime::session_checkpoint::write_checkpoint;

const NAME: &str = "restored";
const MARKER: &str = "saved-command-ran";

fn socket(f: &NativeFixture) -> PathBuf {
    let sockets = f
        .fixture
        .socket_dir()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR);
    fs::create_dir_all(&sockets).unwrap();
    sockets.join(NAME)
}

fn directory(cache: &Path) -> PathBuf {
    cache
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join("session_info")
        .join(NAME)
}

fn offered_runs(f: &NativeFixture) -> Vec<(String, String)> {
    let mut inputs = yinz_runtime::PathInputs::for_root(f.fixture.path());
    inputs.test_cache_dir = Some(f.cache.clone());
    inputs.socket_dir = Some(f.fixture.socket_dir().into());
    let paths = yinz_runtime::RuntimePaths::resolve(&inputs).unwrap();
    yinz_session::sessions::recovery_candidates(&paths)
        .unwrap()
        .into_iter()
        .map(|candidate| (candidate.name, candidate.run))
        .collect()
}

fn save(cache: &Path, text: &str) {
    let info = yinz_types::data::SessionInfo {
        name: NAME.into(),
        ..Default::default()
    };
    write_checkpoint(
        &directory(cache),
        &yinz_session::metadata::session_info::to_string(&info).unwrap(),
        &(text.into(), Default::default()),
    )
    .unwrap();
}

fn held_pane(f: &NativeFixture, stem: &str, marker: &str) -> String {
    let script = f.fixture.path().join(stem);
    yinz_test_support::write_warm_script(
        &script,
        &format!(
            "echo invoked >> {:?}\nprintf '%s\\n' {marker}\nexec /bin/sh",
            script.with_extension("calls")
        ),
    );
    format!("pane command={script:?} start_suspended=true;")
}

fn calls(f: &NativeFixture, stem: &str) -> usize {
    match fs::read_to_string(f.fixture.path().join(stem).with_extension("calls")) {
        Ok(log) => log.lines().count(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        Err(e) => panic!("{e}"),
    }
}

fn seed(f: &NativeFixture, template: bool) {
    let pane = held_pane(f, "saved", MARKER);
    let text = if template {
        format!("layout {{ {pane} }}")
    } else {
        format!("layout {{ tab name=\"explicit\" {{ {pane} }}; }}")
    };
    save(&f.cache, &text);
}

fn client(f: &NativeFixture, global: bool, force: bool, label: &str) -> (Command, PathBuf) {
    let path = f.fixture.path().join(label);
    let mut command = f.command();
    if global {
        command.args(["--session", NAME, "terminal"]);
    } else {
        command.args(["terminal", NAME]);
    }
    if force {
        command.arg("--force-run-commands");
    }
    command
        .env_remove("YINZ_HOST_ID")
        .args(["--headless", "--record"])
        .arg(&path);
    (command, path)
}

fn start(f: &NativeFixture, global: bool, force: bool, label: &str) -> (GuardedChild, PathBuf) {
    let (mut command, path) = client(f, global, force, label);
    (GuardedChild::spawn(&mut command), path)
}

/// Attach to the session [`start`] left running.
fn reattach(f: &NativeFixture, label: &str) -> (GuardedChild, PathBuf) {
    let (mut command, path) = client(f, false, false, label);
    (attach(&mut command, &path), path)
}

fn observed(child: &mut GuardedChild, path: &Path, text: &str) {
    let mut recording = Recording::default();
    while_running(
        child.child(),
        text,
        yinz_test_support::default_timeout(),
        || {
            recording.read(path);
            recording.grid_and_marker(text)
        },
    );
}

fn failure(child: GuardedChild, expected: &[&str]) -> String {
    refused(child.wait_with_output().unwrap(), expected)
}

/// The [`failure`] of a client that a running, responding server's session refuses.
fn live_failure(command: &mut Command, expected: &[&str]) -> String {
    let output = with_every_server_responding(wait_deadline(), || {
        let output = GuardedChild::spawn(command).wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if missed_server(&stderr) {
            return Err(stderr.into_owned());
        }
        Ok(output)
    });
    refused(output, expected)
}

fn refused(output: Output, expected: &[&str]) -> String {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    for item in expected {
        assert!(stderr.contains(item), "{item:?} absent from {stderr}");
    }
    stderr
}

fn counts(f: &NativeFixture) {
    assert_eq!(calls(f, "saved"), 1);
    assert_eq!(
        f.log_text()
            .lines()
            .filter(|line| line.contains("FirstClientConnected:")
                && line.contains("session initialized after"))
            .count(),
        1
    );
}

#[test]
fn saved_command_stays_held_until_enter() {
    let f = NativeFixture::new();
    seed(&f, false);
    let (mut held, path) = start(&f, false, false, "held");
    observed(&mut held, &path, "Waiting to run");
    live_failure(
        &mut client(&f, true, true, "live").0,
        &[
            NAME,
            "Attach without --force-run-commands",
            "yinz terminal -- restored",
        ],
    );
    assert_eq!(calls(&f, "saved"), 0);
    f.action(NAME, &["write", "13"]);
    observed(&mut held, &path, MARKER);
    counts(&f);
}

#[test]
fn forced_template_runs_once_and_next_tab_stays_held() {
    let f = NativeFixture::new();
    seed(&f, true);
    let (mut winner, path) = start(&f, true, true, "forced");
    observed(&mut winner, &path, MARKER);
    f.action(NAME, &["new-tab"]);
    observed(&mut winner, &path, "Waiting to run");
    counts(&f);
    f.action(NAME, &["write", "13"]);
    while_running(
        winner.child(),
        "second invocation",
        yinz_test_support::default_timeout(),
        || (calls(&f, "saved") == 2).then_some(()),
    );
}

#[test]
fn forced_named_restore_keeps_nested_session_options() {
    let f = NativeFixture::new();
    let custom_shell = f.fixture.path().join("custom-shell");
    const SHELL_MARKER: &str = "NATIVE_RESTORE_OPTIONS";
    yinz_test_support::write_warm_script(
        &custom_shell,
        &format!("printf '%s\\n' {SHELL_MARKER}\nexec /bin/sh"),
    );
    let held = held_pane(&f, "saved", MARKER);
    save(&f.cache, &format!("layout {{ {held} pane; }}"));
    let path = f.fixture.path().join("nested-options.frames");
    let mut child = GuardedChild::spawn(
        f.command()
            .args([
                "--session",
                NAME,
                "terminal",
                "--force-run-commands",
                "--headless",
                "--record",
            ])
            .arg(&path)
            .args(["options", "--default-shell"])
            .arg(custom_shell),
    );
    observed(&mut child, &path, MARKER);
    observed(&mut child, &path, SHELL_MARKER);
    counts(&f);
}

#[test]
fn concurrent_restorers_serialize_until_opening_write() {
    let f = NativeFixture::new();
    seed(&f, false);
    let socket = socket(&f);
    let claim = SessionOwnership::acquire(&socket).unwrap().unwrap();
    let (mut winner, path) = start(&f, false, true, "winner");
    while_running(
        winner.child(),
        "launcher holding creation lock",
        yinz_test_support::default_timeout(),
        || {
            (f.log_text().contains("server launcher_pid=")
                && lock_creation(&socket, Instant::now()).is_err())
            .then_some(())
        },
    );
    let (loser, _) = start(&f, false, true, "loser");
    failure(
        loser,
        &[
            socket.to_str().unwrap(),
            "yinz terminal -- restored",
            "another bootstrap",
            "Keep any original --config and --config-dir",
        ],
    );
    assert_eq!(calls(&f, "saved"), 0);
    drop(claim);
    observed(&mut winner, &path, MARKER);
    let (mut attached, path) = reattach(&f, "attached");
    observed(&mut attached, &path, MARKER);
    counts(&f);
    assert_eq!(f.log_text().matches("server launcher_pid=").count(), 1);
}

#[test]
fn unresponsive_after_opening_preserves_initializing_server() {
    let f = NativeFixture::new();
    seed(&f, false);
    let lock = fs::File::create(f.fixture.path().join("data/.host-id.lock")).unwrap();
    lock.lock().unwrap();
    let socket = socket(&f);
    let (mut winner, path) = start(&f, false, true, "winner");
    while_running(
        winner.child(),
        "server waiting for host identity",
        yinz_test_support::default_timeout(),
        || {
            (f.log_text().contains("host identity persistence begin")
                && lock_creation(&socket, Instant::now()).is_ok())
            .then_some(())
        },
    );
    let inode = fs::metadata(&socket).unwrap().ino();
    let (loser, _) = start(&f, false, false, "loser");
    failure(
        loser,
        &[
            socket.to_str().unwrap(),
            "not responding yet",
            "yinz terminal -- restored",
        ],
    );
    assert_eq!(calls(&f, "saved"), 0);
    drop(lock);
    observed(&mut winner, &path, MARKER);
    let (mut attached, path) = reattach(&f, "reattach");
    observed(&mut attached, &path, MARKER);
    assert_eq!(inode, fs::metadata(&socket).unwrap().ino());
    counts(&f);
}

#[test]
fn force_needs_checkpoint_even_with_create_and_layout() {
    let f = NativeFixture::new();
    for global in [false, true] {
        let mut cmd = f.command();
        cmd.arg("--layout").arg(&f.layout);
        if global {
            cmd.args(["--session", NAME, "terminal"]);
        } else {
            cmd.args(["terminal", NAME]);
        }
        failure(
            GuardedChild::spawn(cmd.args(["--headless", "--create", "--force-run-commands"])),
            &[NAME, "requires a saved checkpoint"],
        );
    }
    let socket = socket(&f);
    assert!(!socket.exists());
    let listener = UnixListener::bind(&socket).unwrap();
    let inode = fs::metadata(&socket).unwrap().ino();
    drop(listener);
    failure(
        start(&f, false, false, "refused").0,
        &[
            "refused",
            socket.to_str().unwrap(),
            "yinz terminal -- restored",
        ],
    );
    assert_eq!(fs::metadata(&socket).unwrap().ino(), inode);
    seed(&f, true);
    let (mut client, path) = start(&f, false, true, "reclaim");
    if cfg!(target_os = "linux") {
        observed(&mut client, &path, MARKER);
        counts(&f);
    } else {
        failure(client, &["refused", socket.to_str().unwrap()]);
        assert_eq!(fs::metadata(&socket).unwrap().ino(), inode);
    }
}

#[test]
fn refusal_between_probe_and_attach_keeps_checkpoint_and_socket() {
    let f = NativeFixture::new();
    seed(&f, false);
    let socket = socket(&f);
    let listener = UnixListener::bind(&socket).unwrap();
    let inode = fs::metadata(&socket).unwrap().ino();
    let directory = directory(&f.cache);
    let before = fs::read_link(directory.join("current")).unwrap();
    let (child, _) = start(&f, false, false, "capture");
    let mut stream = negotiation::accept_scripted(&listener);
    assert_eq!(
        negotiation::client_message(&negotiation::read_packet(&mut stream)),
        yinz_ipc::ipc::ClientToServerMsg::ConnStatus
    );
    drop(listener);
    negotiation::write_packet(&mut stream, &negotiation::advertisement(Some(1)));
    failure(
        child,
        &[
            NAME,
            socket.to_str().unwrap(),
            "refused",
            "yinz terminal -- restored",
        ],
    );
    assert_eq!(fs::read_link(directory.join("current")).unwrap(), before);
    assert_eq!(fs::metadata(&socket).unwrap().ino(), inode);
    assert_eq!(calls(&f, "saved"), 0);
    assert!(!f.log_text().contains("server launcher_pid="));
}

#[test]
fn daemon_rechecks_input_under_reader_guard_before_recovery_or_commands() {
    for fault in ["publication", "busy", "config-fifo", "config-kdl"] {
        let f = NativeFixture::new();
        seed(&f, false);
        let directory = directory(&f.cache);
        let run = yinz_runtime::session_recovery::begin(&directory).unwrap();
        yinz_runtime::session_recovery::acknowledge(&directory, &run).unwrap();
        assert!(offered_runs(&f).is_empty());
        let original = fs::read_to_string(&f.config).unwrap();
        let socket = socket(&f);
        let claim = SessionOwnership::acquire(&socket).unwrap().unwrap();
        let (mut child, _) = start(&f, false, true, "bad");
        while_running(
            child.child(),
            "daemon awaiting ownership",
            yinz_test_support::default_timeout(),
            || {
                f.log_text()
                    .contains("startup trace: server ppid=")
                    .then_some(())
            },
        );
        let mut guard = None;
        let reason = match fault {
            "publication" => {
                seed(&f, true);
                "publication changed"
            },
            "busy" => {
                let lock = fs::File::open(directory.join(".checkpoint.lock")).unwrap();
                lock.lock().unwrap();
                guard = Some(lock);
                "busy"
            },
            "config-fifo" => {
                fs::remove_file(&f.config).unwrap();
                nix::unistd::mkfifo(&f.config, nix::sys::stat::Mode::S_IRWXU).unwrap();
                "regular file"
            },
            _ => {
                fs::write(&f.config, "terminal { broken").unwrap();
                f.config.to_str().unwrap()
            },
        };
        drop(claim);
        failure(child, &[reason, NAME, "retry"]);
        drop(guard);
        assert_eq!(
            fs::read_to_string(directory.join("recovery-run")).unwrap(),
            run
        );
        assert_eq!(
            yinz_runtime::session_recovery::pending(&directory).unwrap(),
            None
        );
        assert_eq!(calls(&f, "saved"), 0);
        assert!(!f.log_text().contains("session initialized after"));
        drop(lock_creation(&socket, Instant::now()).unwrap());
        if fault == "config-fifo" {
            fs::remove_file(&f.config).unwrap();
        }
        fs::write(&f.config, original).unwrap();
        // Socket teardown is owned by the rejected daemon.
        let end = Instant::now() + yinz_test_support::default_timeout();
        while socket.exists() {
            assert!(Instant::now() < end);
            std::thread::yield_now();
        }
        assert!(offered_runs(&f).is_empty());
        let (mut retry, capture) = start(&f, false, true, "retry");
        observed(&mut retry, &capture, MARKER);
        counts(&f);
    }
}

#[test]
fn occupied_final_bind_preserves_the_original_recovery_offer() {
    use yinz_runtime::session_checkpoint::{NamedConfig, NamedStartup, SessionCheckpoint};
    let f = NativeFixture::new();
    seed(&f, false);
    let directory = directory(&f.cache);
    let run = yinz_runtime::session_recovery::begin(&directory).unwrap();
    let offers = offered_runs(&f);
    assert_eq!(offers, vec![(NAME.into(), run)]);
    let checkpoint = SessionCheckpoint::read_named(&directory)
        .unwrap()
        .existing_layout_path()
        .unwrap();
    let selected = NamedStartup {
        name: NAME.into(),
        session_info_dir: directory.parent().unwrap().to_owned(),
        checkpoint,
        config: NamedConfig {
            main: Some(f.config.clone()),
            layers: Some(f.config_dir.clone()),
            bootstrap_dir: None,
            required: true,
            candidates: vec![],
        },
        force: true,
    };
    let original = snapshot(&directory);
    let socket = socket(&f);
    fs::write(&socket, b"occupied").unwrap();
    // Exercise the daemon with the selection the opener had already made.
    assert_success(
        f.command()
            .arg("--server")
            .arg(&socket)
            .arg("--named-native-startup")
            .arg(serde_json::to_string(&selected).unwrap())
            .output()
            .unwrap(),
    );
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    while !f.log_text().contains("start session listener") {
        assert!(Instant::now() < deadline, "{}", f.log_text());
        std::thread::park_timeout(Duration::from_millis(10));
    }
    assert_eq!(fs::read(&socket).unwrap(), b"occupied");
    assert_eq!(snapshot(&directory), original);
    assert_eq!(calls(&f, "saved"), 0);
    fs::remove_file(&socket).unwrap();
    assert_eq!(offered_runs(&f), offers);
}

fn pane_list(f: &NativeFixture) -> Vec<serde_json::Value> {
    let output = f
        .command()
        .args(["--session", NAME, "action", "list-panes", "--all", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn floating_startup_uses_each_tabs_effective_list_and_preserves_template() {
    for force in [false, true] {
        let f = NativeFixture::new();
        let inherited = held_pane(&f, "inherited", "inherited-marker")
            .replace("pane command", "pane name=\"inherited-float\" command");
        let explicit = held_pane(&f, "explicit", "explicit-marker")
            .replace("pane command", "pane name=\"explicit-float\" command");
        save(
            &f.cache,
            &format!(
                "layout {{
          new_tab_template {{ pane; floating_panes {{ {inherited} }}; }}
          tab name=\"first\" {{ pane; }}
          tab name=\"second\" {{ pane; floating_panes {{ {explicit} }}; }}
        }}"
            ),
        );
        let (mut client, path) = start(&f, false, force, "floating");
        observed(
            &mut client,
            &path,
            if force {
                "inherited-marker"
            } else {
                "Waiting to run"
            },
        );
        let panes = pane_list(&f);
        for title in ["inherited-float", "explicit-float"] {
            assert_eq!(
                panes
                    .iter()
                    .filter(|p| p["title"] == title && p["is_floating"] == true)
                    .count(),
                1,
                "{panes:?}"
            );
        }
        if force {
            let explicit = panes
                .iter()
                .find(|p| p["title"] == "explicit-float")
                .unwrap();
            assert!(explicit["tab_name"].as_str().unwrap().ends_with("second"));
            f.action(NAME, &["focus-pane-id", &explicit["id"].to_string()]);
            observed(&mut client, &path, "explicit-marker");
            assert_eq!(calls(&f, "inherited"), 1);
            assert_eq!(calls(&f, "explicit"), 1);
            f.action(NAME, &["new-tab", "--name", "later"]);
            let later = while_running(
                client.child(),
                "later floating pane",
                yinz_test_support::default_timeout(),
                || {
                    pane_list(&f).into_iter().find(|p| {
                        p["tab_name"].as_str().unwrap().ends_with("later")
                            && p["title"] == "inherited-float"
                    })
                },
            );
            f.action(NAME, &["focus-pane-id", &later["id"].to_string()]);
            observed(&mut client, &path, "Waiting to run");
        }
        assert_eq!(calls(&f, "inherited"), usize::from(force));
        f.action(NAME, &["write", "13"]);
        observed(&mut client, &path, "inherited-marker");
        assert_eq!(calls(&f, "inherited"), 1 + usize::from(force));
    }
}

fn snapshot(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let mut entries = std::collections::BTreeMap::new();
    for item in fs::read_dir(dir).unwrap() {
        let item = item.unwrap();
        let kind = item.file_type().unwrap();
        let path = PathBuf::from(item.file_name());
        if kind.is_dir() {
            entries.insert(path.clone(), vec![]);
            entries.extend(
                snapshot(&item.path())
                    .into_iter()
                    .map(|(name, data)| (path.join(name), data)),
            );
        } else if kind.is_symlink() {
            entries.insert(
                path,
                fs::read_link(item.path())
                    .unwrap()
                    .as_os_str()
                    .as_encoded_bytes()
                    .to_vec(),
            );
        } else {
            entries.insert(path, fs::read(item.path()).unwrap());
        }
    }
    entries
}

#[test]
fn checkpoint_namespace_covers_command_save_and_intentional_shutdown() {
    for reject in [false, true] {
        let f = NativeFixture::new();
        let other = f.fixture.path().join("child-cache");
        seed(&f, false);
        let decoy = held_pane(&f, "decoy", "wrong-store-marker");
        save(&other, &format!("layout {{ {decoy} }}"));
        let main = fs::read_to_string(&f.config).unwrap();
        fs::write(
            &f.config,
            format!(
                "{main}\nsession_serialization true\nenv {{ YINZ_TEST_CACHE_DIR {other:?}; }}\n"
            ),
        )
        .unwrap();
        let selected = directory(&f.cache);
        let decoy = directory(&other);
        for directory in [&selected, &decoy] {
            let run = yinz_runtime::session_recovery::begin(directory).unwrap();
            yinz_runtime::session_recovery::acknowledge(directory, &run).unwrap();
        }
        let original = snapshot(&selected);
        let untouched = snapshot(&decoy);
        let socket = socket(&f);
        let claim = SessionOwnership::acquire(&socket).unwrap().unwrap();
        let (mut child, capture) = start(&f, false, true, "selected");
        while_running(
            child.child(),
            "daemon reaching ownership",
            yinz_test_support::default_timeout(),
            || {
                f.log_text()
                    .contains("startup trace: server ppid=")
                    .then_some(())
            },
        );
        let lock = fs::File::open(selected.join(".checkpoint.lock")).unwrap();
        if reject {
            lock.lock().unwrap();
        }
        drop(claim);
        if reject {
            failure(child, &["busy", NAME]);
            drop(lock);
            assert_eq!(snapshot(&selected), original);
        } else {
            observed(&mut child, &capture, MARKER);
            counts(&f);
            let run = yinz_runtime::session_recovery::pending(&selected)
                .unwrap()
                .unwrap();
            f.action(NAME, &["rename-tab", "saved-in-A"]);
            f.action(NAME, &["save-session"]);
            while_running(
                child.child(),
                "named tab in selected checkpoint",
                yinz_test_support::default_timeout(),
                || {
                    let checkpoint =
                        yinz_runtime::session_checkpoint::SessionCheckpoint::read(&selected)
                            .unwrap();
                    let logical = fs::read_link(selected.join("current")).unwrap();
                    if original[Path::new("current")] == logical.as_os_str().as_encoded_bytes() {
                        return None;
                    }
                    let layout = fs::read_to_string(checkpoint.layout_path()).unwrap();
                    let metadata = fs::read_to_string(checkpoint.metadata_path()).unwrap();
                    assert!(!metadata.is_empty());
                    let parsed = yinz_config::kdl::layout::from_kdl(
                        &layout,
                        Some(checkpoint.layout_path().to_str().unwrap().into()),
                        None,
                        None,
                    )
                    .unwrap();
                    parsed
                        .tabs()
                        .iter()
                        .any(|(name, _, _)| name.as_deref() == Some("saved-in-A"))
                        .then_some(())
                },
            );
            assert_eq!(snapshot(&decoy), untouched);
            assert_success(f.command().args(["kill-session", NAME]).output().unwrap());
            let _ = child.wait_with_output().unwrap();
            let deadline = Instant::now() + yinz_test_support::default_timeout();
            while SessionOwnership::acquire(&socket).unwrap().is_none() {
                assert!(Instant::now() < deadline);
                std::thread::park_timeout(Duration::from_millis(10));
            }
            assert_eq!(
                fs::read_to_string(selected.join("recovery-run")).unwrap(),
                run
            );
            assert!(selected.join(format!("recovery-ack-{run}")).is_file());
        }
        assert_eq!(calls(&f, "decoy"), 0);
        assert_eq!(snapshot(&decoy), untouched);
    }
}

#[test]
fn explicitly_selected_config_wins_over_conflicting_inherited_selectors() {
    let f = NativeFixture::new();
    let fifo = f.fixture.path().join("config-fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let main = fs::read_to_string(&f.config).unwrap();
    fs::write(
        &f.config,
        format!("{main}\nenv {{ SELECTED_SETTING \"selected-config-marker\"; }}"),
    )
    .unwrap();
    let pane = held_pane(&f, "saved", "$SELECTED_SETTING");
    save(&f.cache, &format!("layout {{ {pane} }}"));
    let launch = |label: &str, force: bool| {
        let capture = f.fixture.path().join(label);
        let mut command = f.terminal(NAME, false, &capture);
        command
            .env("YINZ_CONFIG_FILE", &fifo)
            .env("YINZ_CONFIG_DIR", f.fixture.path().join("wrong-config-dir"))
            .arg("--headless");
        if force {
            command.arg("--force-run-commands");
        }
        (command, capture)
    };
    let (mut command, capture) = launch("explicit-config", true);
    let mut client = GuardedChild::spawn(&mut command);
    observed(&mut client, &capture, "selected-config-marker");
    counts(&f);
    live_failure(
        &mut launch("live-force", true).0,
        &[
            "yinz terminal -- restored",
            "Keep any original --config and --config-dir options before terminal",
        ],
    );
    let (mut command, capture) = launch("reattach", false);
    let mut attached = attach(&mut command, &capture);
    observed(&mut attached, &capture, "selected-config-marker");
}

#[test]
fn named_attach_prefers_daemon_exit_reason_when_offer_write_fails() {
    use prost::Message;
    use yinz_ipc::{
        client_server_contract::client_server_contract as wire,
        ipc::{ExitReason, ServerToClientMsg},
    };
    for reason in [Some("checkpoint publication changed after preflight"), None] {
        let f = NativeFixture::new();
        let socket = socket(&f);
        let listener = UnixListener::bind(socket).unwrap();
        let (child, mut stream) =
            negotiation::attach_scripted(&mut client(&f, false, false, "error").0, &listener);
        stream.shutdown(std::net::Shutdown::Read).unwrap();
        negotiation::write_packet(&mut stream, &negotiation::advertisement(Some(1)));
        if let Some(reason) = reason {
            let message = wire::ServerToClientMsg::from(ServerToClientMsg::Exit {
                exit_reason: ExitReason::Error(reason.into()),
            });
            negotiation::write_packet(&mut stream, &message.encode_to_vec());
        }
        drop(stream);
        failure(
            child,
            &[reason.unwrap_or("stopped accepting startup messages")],
        );
    }
}

#[test]
fn checkpoint_lock_must_be_regular_and_available_even_for_create() {
    let f = NativeFixture::new();
    let directory = directory(&f.cache);
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join(".checkpoint.lock");
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    for expected in ["regular file", "busy"] {
        let guard = if expected == "busy" {
            fs::remove_file(&path).unwrap();
            let file = fs::File::create(&path).unwrap();
            file.lock().unwrap();
            Some(file)
        } else {
            None
        };
        let child =
            GuardedChild::spawn(
                f.command()
                    .args(["terminal", NAME, "--headless", "--create"]),
            );
        failure(child, &[expected, NAME]);
        assert!(!socket(&f).exists());
        drop(guard);
    }
}

fn implicit_command(f: &NativeFixture, binary: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = f.isolated_command(binary);
    command
        .env("XDG_CONFIG_HOME", f.fixture.path().join("xdg"))
        .env_remove("YINZ_CONFIG_FILE")
        .env_remove("YINZ_CONFIG_DIR");
    command
}

fn implicit_directories(f: &NativeFixture) -> [PathBuf; 2] {
    let root = f.fixture.path();
    let out = root.join("config-search");
    assert_success(
        implicit_command(f, std::env::current_exe().unwrap())
            .env("YINZ_TEST_CAPTURE_CONFIG_SEARCH", &out)
            .args(["--exact", "resurrection::implicit_main_and_layers_remain_selected_for_watcher_and_managed_writes"])
            .output()
            .unwrap(),
    );
    let dirs: [PathBuf; 2] = serde_json::from_slice(&fs::read(out).unwrap()).unwrap();
    let [home, platform] = &dirs;
    assert!(
        home.starts_with(root) && platform.starts_with(root) && home != platform && !home.exists()
    );
    dirs
}

#[test]
fn named_first_run_loads_a_site_plugin_by_relative_file_url() {
    use yinz_runtime::{session_checkpoint::NamedStartup, PathInputs, RuntimePaths};

    let f = NativeFixture::new();
    // Freeze a real opening with a fixture-owned system directory instead of writing /etc.
    let root = f.fixture.path();
    let mut inputs = PathInputs::for_root(root);
    inputs.test_cache_dir = Some(f.cache.clone());
    inputs.socket_dir = Some(f.fixture.socket_dir().into());
    let site = &inputs.system_config_dir;
    fs::create_dir_all(site.join("plugins")).unwrap();
    fs::create_dir_all(site.join("config.d")).unwrap();
    let manifest =
        yinz_test_support::stage_sdk_peer(&site.join("plugins"), "site", "").join("plugin.kdl");
    fs::write(
        manifest,
        "runner \"exec\"\ncommand \"./peer\" \"marker\" \"SITE_WORKER_READY\"\n",
    )
    .unwrap();
    fs::write(
        site.join("config.d/site.kdl"),
        r#"detachable_panes false
load_plugins clear-defaults=true { "file:site/plugin.kdl"; }"#,
    )
    .unwrap();
    let paths = RuntimePaths::resolve(&inputs).unwrap();
    let (config, choice) =
        yinz_config::config::Config::select_named_config(None, None, paths.config()).unwrap();
    let message = yinz_client::native_first_message(
        &paths,
        &yinz_cli::args::CliArgs {
            data_dir: Some(root.join("data")),
            ..Default::default()
        },
        &config.options,
        &config.env,
        Some(yinz_types::data::LayoutInfo::File(
            f.layout.to_str().unwrap().into(),
            Default::default(),
        )),
        None,
        Some(&choice),
        yinz_types::pane_size::Size {
            rows: 30,
            cols: 100,
        },
        true,
        false,
        false,
        None,
    );
    let selection = NamedStartup {
        name: NAME.into(),
        session_info_dir: paths.session_info_dir().into(),
        checkpoint: None,
        config: choice,
        force: false,
    };
    let socket = socket(&f);
    assert_success(
        f.command()
            .arg("--server")
            .arg(&socket)
            .args(["--server-termios", "null", "--named-native-startup"])
            .arg(serde_json::to_string(&selection).unwrap())
            .output()
            .unwrap(),
    );
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    // The path appears at bind(), before the daemon can accept a connection.
    let stream = loop {
        match yinz_ipc::consts::ipc_connect(&socket) {
            Ok(stream) => break stream,
            Err(error) => {
                assert!(
                    matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                    ) && Instant::now() < deadline,
                    "failed to connect to {}: {error}\n{}",
                    socket.display(),
                    f.log_text()
                );
                std::thread::park_timeout(Duration::from_millis(10));
            },
        }
    };
    let mut sender =
        yinz_ipc::ipc::IpcSenderWithContext::<yinz_ipc::ipc::ClientToServerMsg>::new(stream);
    sender.send_client_msg_until(message, deadline).unwrap();
    let wait_for_plugin = |marker: &str| {
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        while !f.log_text().contains(marker) {
            assert!(
                Instant::now() < deadline,
                "missing {marker}: {}",
                f.log_text()
            );
            std::thread::park_timeout(Duration::from_millis(20));
        }
    };
    wait_for_plugin("SITE_WORKER_READY");
    let main = selection.config.main.unwrap();
    assert!(main.is_file());
    // A managed reconfigure sends the directory to the plugin host again.
    let manifest =
        yinz_test_support::stage_sdk_peer(&site.join("plugins"), "second", "").join("plugin.kdl");
    fs::write(
        manifest,
        "runner \"exec\"\ncommand \"./peer\" \"marker\" \"SECOND_SITE_WORKER_READY\"\n",
    )
    .unwrap();
    let user_plugins = main.parent().unwrap().join("plugins");
    fs::create_dir(&user_plugins).unwrap();
    let manifest = yinz_test_support::stage_sdk_peer(&user_plugins, "mine", "").join("plugin.kdl");
    fs::write(
        manifest,
        "runner \"exec\"\ncommand \"./peer\" \"marker\" \"USER_WORKER_READY\"\n",
    )
    .unwrap();
    f.action(
        NAME,
        &[
            "reconfigure",
            "--write",
            "--kdl",
            r#"default_mode "locked"
load_plugins { "file:second/plugin.kdl"; "file:mine/plugin.kdl"; }"#,
        ],
    );
    wait_for_plugin("SECOND_SITE_WORKER_READY");
    wait_for_plugin("USER_WORKER_READY");
    assert!(main
        .parent()
        .unwrap()
        .join("config.d/yinz-managed.kdl")
        .is_file());
    assert!(!site.join("config.d/yinz-managed.kdl").exists());
}

#[test]
fn implicit_bootstrap_preserves_drop_ins_and_managed_settings_for_the_next_launch() {
    let f = NativeFixture::new();
    let [home, platform] = implicit_directories(&f);
    let layers = platform.join("config.d");
    fs::create_dir_all(&layers).unwrap();
    fs::write(
        layers.join("user.kdl"),
        format!(
            "{}\nenv {{ LAYER_MARKER \"user-drop-in\"; }}",
            native_config(NATIVE_PADDING)
        ),
    )
    .unwrap();
    fs::write(&f.layout, r#"layout { tab { pane command="/bin/sh" { args "-c" "echo $LAYER_MARKER; exec /bin/sh"; }; }; }"#).unwrap();
    for name in ["first-launch", "second-launch"] {
        let capture = f.fixture.path().join(name);
        let mut client = GuardedChild::spawn(
            implicit_command(&f, env!("CARGO_BIN_EXE_yinz"))
                .arg("--data-dir")
                .arg(f.fixture.path().join("data"))
                .arg("--layout")
                .arg(&f.layout)
                .args(["terminal", name, "--create", "--headless", "--record"])
                .arg(&capture),
        );
        observed(&mut client, &capture, "user-drop-in");
        if name == "first-launch" {
            assert!(platform.join("config.kdl").is_file());
            f.action(
                name,
                &[
                    "reconfigure",
                    "--write",
                    "--kdl",
                    "terminal { underline_offset -4; }",
                ],
            );
            assert!(fs::read_to_string(layers.join("yinz-managed.kdl"))
                .unwrap()
                .contains("underline_offset -4"));
        } else {
            // This saved-only metric accepts a runtime edit only when it already has that value.
            f.action(
                name,
                &["reconfigure", "--kdl", "terminal { underline_offset -4; }"],
            );
        }
        assert!(!home.exists());
        assert_success(f.command().args(["kill-session", name]).output().unwrap());
        assert_success(client.wait_with_output().unwrap());
    }
}

#[test]
fn implicit_main_and_layers_remain_selected_for_watcher_and_managed_writes() {
    if let Some(output) = std::env::var_os("YINZ_TEST_CAPTURE_CONFIG_SEARCH") {
        let paths = yinz_runtime::RuntimePaths::from_process().unwrap();
        fs::write(
            output,
            serde_json::to_vec(&[
                paths.config().home_config_dir().unwrap(),
                paths.config().xdg_config_dir().unwrap(),
            ])
            .unwrap(),
        )
        .unwrap();
        return;
    }
    let f = NativeFixture::new();
    let root = f.fixture.path();
    let [home, platform] = implicit_directories(&f);
    let layers = platform.join("config.d");
    fs::create_dir_all(&layers).unwrap();
    fs::write(layers.join("theme.kdl"), "pane_frames true").unwrap();
    let main = platform.join("config.kdl");
    let config = |offset| native_config(&format!("{NATIVE_PADDING} underline_offset {offset};"));
    fs::write(&main, config(-2)).unwrap();
    seed(&f, true);
    let capture = root.join("implicit");
    let mut command = implicit_command(&f, env!("CARGO_BIN_EXE_yinz"));
    let mut child = GuardedChild::spawn(
        command
            .arg("--data-dir")
            .arg(root.join("data"))
            .args([
                "terminal",
                NAME,
                "--force-run-commands",
                "--headless",
                "--record",
            ])
            .arg(&capture),
    );
    observed(&mut child, &capture, MARKER);
    assert_eq!(pane_list(&f).len(), 1, "unexpected setup wizard");
    assert!(!home.exists());
    // Equivalent runtime edits of this saved-only metric succeed. A different value is rejected.
    let probe = |offset| {
        f.command()
            .args([
                "--session",
                NAME,
                "action",
                "reconfigure",
                "--kdl",
                &format!("terminal {{ underline_offset {offset}; }}"),
            ])
            .output()
            .unwrap()
    };
    assert_success(probe(-2));
    assert!(!probe(-3).status.success());
    fs::write(&main, config(-3)).unwrap();
    while_running(
        child.child(),
        "reload of selected main",
        yinz_test_support::default_timeout(),
        || {
            f.log_text()
                .contains("native recording received ConfigFileUpdated")
                .then_some(())
        },
    );
    assert_success(probe(-3));
    f.action(
        NAME,
        &[
            "reconfigure",
            "--write",
            "--kdl",
            "terminal { underline_offset -4; }",
        ],
    );
    assert!(fs::read_to_string(layers.join("yinz-managed.kdl"))
        .unwrap()
        .contains("underline_offset -4"));
    assert!(!home.exists());
}

#[test]
fn headless_live_attach_before_initialization_reports_retry_and_leaves_daemon_available() {
    let f = NativeFixture::new();
    let socket = socket(&f);
    assert_success(
        f.command()
            .arg("--server")
            .arg(&socket)
            .args(["--server-termios", "null"])
            .output()
            .unwrap(),
    );
    let timeout = yinz_test_support::default_timeout();
    let end = Instant::now() + timeout;
    let stream = yinz_client::os_input_output::connect_with_deadline(
        &socket,
        timeout,
        Duration::from_millis(5),
    )
    .unwrap();
    let inode = fs::metadata(&socket).unwrap().ino();
    live_failure(
        &mut client(&f, false, false, "early").0,
        &["still starting", "yinz terminal -- restored"],
    );
    let mut sender =
        yinz_ipc::ipc::IpcSenderWithContext::<yinz_ipc::ipc::ClientToServerMsg>::new(stream);
    let mut reader = sender
        .get_receiver::<yinz_ipc::ipc::ServerToClientMsg>()
        .unwrap();
    sender
        .send_client_msg_until(
            yinz_ipc::ipc::ClientToServerMsg::FirstClientConnected {
                cli_assets: yinz_types::input::cli_assets::CliAssets {
                    layout: Some(yinz_types::data::LayoutInfo::File(
                        f.layout.to_str().unwrap().into(),
                        Default::default(),
                    )),
                    config_file_path: Some(f.config.clone()),
                    config_dir: Some(f.config_dir.clone()),
                    data_dir: Some(f.fixture.path().join("data")),
                    terminal_window_size: yinz_types::pane_size::Size {
                        rows: 40,
                        cols: 120,
                    },
                    ..Default::default()
                },
            },
            end,
        )
        .unwrap();
    loop {
        match reader.recv_server_msg_until(end) {
            yinz_ipc::ipc::IpcRecv::Msg(yinz_ipc::ipc::ServerToClientMsg::Render { .. }, _) => {
                break
            },
            yinz_ipc::ipc::IpcRecv::Msg(_, _) => {},
            _ => panic!("initializer never received a render"),
        }
    }
    let (mut client, capture) = reattach(&f, "late");
    observed(&mut client, &capture, CONTENT);
    assert_eq!(fs::metadata(&socket).unwrap().ino(), inode);
}

#[cfg(target_os = "macos")]
#[test]
fn full_live_backlog_preserves_occupied_endpoint_with_force_or_create() {
    use nix::sys::socket::{listen, Backlog};
    let f = NativeFixture::new();
    seed(&f, true);
    let path = socket(&f);
    let listener = UnixListener::bind(&path).unwrap();
    listen(&listener, Backlog::new(1).unwrap()).unwrap();
    let inode = path.metadata().unwrap().ino();
    let mut queued = vec![];
    loop {
        match yinz_ipc::consts::ipc_connect(&path) {
            Ok(stream) => {
                queued.push(stream);
                assert!(queued.len() < 64);
            },
            Err(e) => {
                assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused);
                break;
            },
        }
    }
    for flag in ["--create", "--force-run-commands"] {
        failure(
            GuardedChild::spawn(f.command().args(["terminal", NAME, "--headless", flag])),
            &[
                "refused",
                path.to_str().unwrap(),
                "yinz terminal -- restored",
            ],
        );
        assert_eq!(path.metadata().unwrap().ino(), inode);
    }
    for _ in queued {
        drop(listener.accept().unwrap());
    }
    let _live = yinz_ipc::consts::ipc_connect(&path).unwrap();
    drop(listener.accept().unwrap());
    assert_eq!(calls(&f, "saved"), 0);
}

#[test]
fn flat_checkpoint_restores_and_invalid_or_unrepresentable_saves_never_run_decoys() {
    use std::os::unix::ffi::OsStringExt;
    let f = NativeFixture::new();
    let dir = directory(&f.cache);
    fs::create_dir_all(&dir).unwrap();
    let layout = dir.join("session-layout.kdl");
    fs::write(&layout, "layout { invalid").unwrap();
    for flag in ["--create", "--force-run-commands"] {
        let child = GuardedChild::spawn(f.command().arg("--layout").arg(&f.layout).args([
            "terminal",
            NAME,
            "--headless",
            flag,
        ]));
        failure(
            child,
            &[layout.to_str().unwrap(), "parse resurrection layout"],
        );
        assert!(!socket(&f).exists());
    }
    let raw = f
        .fixture
        .path()
        .join(std::ffi::OsString::from_vec(b"cache-\xff".to_vec()));
    if fs::create_dir(&raw).is_ok() {
        let sibling = PathBuf::from(raw.to_string_lossy().as_ref());
        let decoy = held_pane(&f, "wrong", "wrong-marker");
        save(&sibling, &format!("layout {{ {decoy} }}"));
        // The raw namespace also contains a real checkpoint; a lossy handoff could select its sibling.
        save(&raw, &format!("layout {{ {decoy} }}"));
        let child = GuardedChild::spawn(f.command().env("YINZ_TEST_CACHE_DIR", &raw).args([
            "terminal",
            NAME,
            "--headless",
            "--force-run-commands",
        ]));
        failure(child, &["UTF-8 representable", "checkpoint"]);
        assert_eq!(calls(&f, "wrong"), 0);
    }
    let pane = held_pane(&f, "saved", MARKER);
    fs::write(&layout, format!("layout {{ {pane} }}")).unwrap();
    let (mut client, capture) = start(&f, false, true, "flat");
    observed(&mut client, &capture, MARKER);
    counts(&f);
}

#[test]
fn named_probe_deadline_covers_fragmented_prefix_and_payload() {
    use std::io::Write;
    for split in [1, 5] {
        let f = NativeFixture::new();
        let path = socket(&f);
        let listener = UnixListener::bind(&path).unwrap();
        let inode = path.metadata().unwrap().ino();
        let (child, _) = start(&f, false, false, "slow-probe");
        let mut stream = negotiation::accept_scripted(&listener);
        assert_eq!(
            negotiation::client_message(&negotiation::read_packet(&mut stream)),
            yinz_ipc::ipc::ClientToServerMsg::ConnStatus
        );
        let payload = negotiation::advertisement_with_generation(Some(1), Some(vec![7; 16]));
        let mut frame = (payload.len() as u32).to_le_bytes().to_vec();
        frame.extend(payload);
        stream.write_all(&frame[..split]).unwrap();
        // Each piece is timely relative to the previous one. The whole frame exceeds 500ms.
        for byte in &frame[split..] {
            std::thread::park_timeout(Duration::from_millis(50));
            if stream.write_all(&[*byte]).is_err() {
                break;
            }
        }
        failure(
            child,
            &[
                path.to_str().unwrap(),
                "not responding yet",
                "yinz terminal -- restored",
            ],
        );
        assert_eq!(path.metadata().unwrap().ino(), inode);
    }
}

#[test]
fn offer_write_failure_without_a_terminal_reason_respects_capture_deadline() {
    let f = NativeFixture::new();
    let path = socket(&f);
    let listener = UnixListener::bind(path).unwrap();
    let (child, mut peer) = negotiation::attach_scripted(
        f.command()
            .args(["terminal", NAME, "--headless", "--duration-secs", "2"]),
        &listener,
    );
    peer.shutdown(std::net::Shutdown::Read).unwrap();
    negotiation::write_packet(&mut peer, &negotiation::advertisement(Some(1)));
    failure(
        child,
        &[
            "stopped accepting startup messages",
            "yinz terminal -- restored",
        ],
    );
}

#[test]
fn absent_or_unnamed_force_targets_leave_inventory_unchanged() {
    let f = NativeFixture::new();
    for global in [false, true] {
        let mut cmd = f.command();
        if global {
            cmd.args(["--session", NAME, "terminal"]);
        } else {
            cmd.args(["terminal", NAME]);
        }
        failure(
            GuardedChild::spawn(cmd.arg("--headless")),
            &["does not exist", "--create restored"],
        );
    }
    seed(&f, false);
    let (mut live, capture) = start(&f, true, false, "held");
    observed(&mut live, &capture, "Waiting to run");
    failure(
        GuardedChild::spawn(
            f.command()
                .args(["terminal", "--headless", "--force-run-commands"]),
        ),
        &["explicitly named local checkpoint"],
    );
    assert_eq!(calls(&f, "saved"), 0);
    let status = f
        .command()
        .args(["list-sessions", "--short"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(status.stdout).unwrap().trim(), NAME);
}

#[test]
fn valid_checkpoint_still_requires_valid_supplied_layout() {
    let f = NativeFixture::new();
    seed(&f, true);
    fs::write(&f.layout, "layout { invalid").unwrap();
    let child = GuardedChild::spawn(f.command().arg("--layout").arg(&f.layout).args([
        "terminal",
        NAME,
        "--headless",
        "--force-run-commands",
    ]));
    failure(
        child,
        &[
            "load native client configuration",
            f.layout.to_str().unwrap(),
        ],
    );
    assert!(!socket(&f).exists());
    assert_eq!(calls(&f, "saved"), 0);
}

#[test]
fn session_palette_switches_to_a_saved_current_server_session() {
    use std::io::{Read, Write};
    struct Text(String);
    impl vte::Perform for Text {
        fn print(&mut self, c: char) {
            self.0.push(c);
        }
    }
    let f = NativeFixture::new();
    seed(&f, false);
    fs::write(
        &f.config,
        r#"
detachable_panes false
pane_animations false
load_plugins clear-defaults=true { "yinz:session-palette" { shared true; }; }
keybinds { normal { bind "Ctrl Alt p" { ToggleCommandPalette; }; }; }
"#,
    )
    .unwrap();
    let mut command = f.command();
    command
        .arg("--layout")
        .arg(&f.layout)
        .args(["attach", "source", "--create"])
        // SDK builtins run only from a server that verified its own executable.
        .env_remove("YINZ_TEST_WORKER_BINARY")
        .env_remove("YINZ_TEST_WORKER_GENERATION");
    let (mut child, mut terminal) = super::index::ansi_client(&mut command);
    let mut parser = vte::Parser::new();
    let mut step = |input: &[u8], markers: &[&str]| {
        terminal.write_all(input).unwrap();
        let mut text = Text(String::new());
        let mut buf = [0; 8192];
        while_running(
            child.child(),
            markers[0],
            yinz_test_support::default_timeout(),
            || {
                match terminal.read(&mut buf) {
                    Ok(n) => parser.advance(&mut text, &buf[..n]),
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) => {},
                    Err(e) => panic!("reading palette: {e}"),
                }
                // A previous frame can still highlight the destination before the query appears.
                let mut remaining = text.0.as_str();
                for marker in markers {
                    remaining = remaining.split_once(marker)?.1;
                }
                Some(())
            },
        );
    };
    step(b"", &[CONTENT]);
    step(b"\x1b[112;7u", &["Do · Project:"]);
    // The query can render before the session provider supplies a selected row.
    step(
        "Switch session…".as_bytes(),
        &["> Switch session…", "› Switch session…"],
    );
    step(b"\r", &["Local / restored", "Saved"]);
    step(
        NAME.as_bytes(),
        &["> restored", "› Local / restored", "Saved"],
    );
    step(b"\r", &["Waiting to run"]);
    assert_eq!(calls(&f, "saved"), 0);
    step(b"\r", &[MARKER]);
    step(b"printf 'promoted-%s\\n' input\r", &["promoted-input"]);
    assert_eq!(calls(&f, "saved"), 1);
    f.action("source", &["list-panes"]);
    f.action(NAME, &["detach"]);
    assert_success(child.wait_with_output().unwrap());
}
