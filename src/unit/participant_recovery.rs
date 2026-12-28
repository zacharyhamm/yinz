//! Exercise the on-disk ordering contract through fresh production helpers.
use super::*;
use crate::live_update::{transport::command_output, ParticipantReceipt};
use serde_json::{json, Value};
use yinz_types::update_client::{ParticipantInvocation, PARTICIPANT_ARG};

type Reply = Result<Value, String>;

fn operation() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn prepare(operation: &str, release: &Value) -> ParticipantRequest {
    ParticipantRequest::Prepare {
        operation: operation.into(),
        release: release.clone(),
    }
}

fn rollback(operation: &str, prepare_unconfirmed: bool) -> ParticipantRequest {
    ParticipantRequest::Rollback {
        operation: operation.into(),
        prepare_unconfirmed,
    }
}

fn invocation(
    fixture: &Fixture,
    executable: &Path,
    request: ParticipantRequest,
) -> ParticipantInvocation {
    ParticipantInvocation {
        executable: executable.into(),
        data_dir: Some(fixture.data.clone()),
        request,
    }
}

fn invoke(fixture: &Fixture, executable: &Path, request: ParticipantRequest) -> Reply {
    use std::io::{Seek, SeekFrom};
    let mut input = tempfile::tempfile().unwrap();
    serde_json::to_writer(&mut input, &invocation(fixture, executable, request)).unwrap();
    input.seek(SeekFrom::Start(0)).unwrap();
    let mut helper = fixture.isolated_command(&Fixture::built_binary());
    let output = command_output(helper.arg(PARTICIPANT_ARG), input, TIMEOUT).unwrap();
    serde_json::from_slice(&output).unwrap()
}

fn refused(reply: Reply, expected: &str) {
    let error = reply.expect_err("helper should have refused this operation");
    assert!(
        error.contains(expected),
        "expected {expected:?} in {error:?}"
    );
}

fn assert_prepare_busy(reply: Reply, operation: &str) {
    let error = reply.expect_err("rollback should refuse while preparation holds the lock");
    assert!(
        error.contains(operation)
            && error.contains("is busy")
            && error.contains("Wait for preparation to finish")
            && error.contains("yinz update --recover --session SESSION")
            && error.contains("--data-dir")
            && error.contains("YINZ_SOCKET_DIR"),
        "{error}"
    );
}

#[test]
fn participant_recovery_order_legacy_lock_alias_and_receipt_write_retry() {
    use sha2::{Digest, Sha256};
    let fixture = Fixture::new();
    let op = operation();
    let alias = fixture.root.path().join("alias");
    std::os::unix::fs::symlink(&fixture.binary, &alias).unwrap();
    // Reproduce the shipped Prepare lock path independently of ParticipantReceipt.
    let key = crate::update::hex(&Sha256::digest(
        fixture
            .binary
            .canonicalize()
            .unwrap()
            .as_os_str()
            .as_encoded_bytes(),
    ));
    let directory = fixture.data.join("updates").join(&op).join("participants");
    fs::create_dir_all(&directory).unwrap();
    let pin = directory.join(format!("{key}.json"));
    let lock_path = pin.with_extension("lock");
    let legacy = File::create(&lock_path).unwrap();
    legacy.try_lock().unwrap();
    for flag in [true, false] {
        assert_prepare_busy(invoke(&fixture, &alias, rollback(&op, flag)), &op);
        assert!(!pin.exists());
    }
    drop(legacy);
    let output = String::from_utf8(fixture.success(&["update", "--recover"])).unwrap();
    assert!(
        output.contains("No update journal found for this installation"),
        "{output}"
    );
    assert!(
        output.contains("yinz update --recover --session SESSION")
            && output.contains("YINZ_SOCKET_DIR"),
        "{output}"
    );
    assert!(!pin.exists());
    fs::create_dir(&pin).unwrap();
    refused(
        invoke(&fixture, &alias, rollback(&op, true)),
        "publish update journal",
    );
    fs::remove_dir(&pin).unwrap();
    for flag in [true, false] {
        assert_eq!(
            invoke(&fixture, &alias, rollback(&op, flag)).unwrap(),
            "rolled_back"
        );
    }
    let marker = fs::read(&pin).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&marker).unwrap(),
        "rolled_back"
    );
    refused(
        invoke(
            &fixture,
            &fixture.binary,
            prepare(&op, &json!({"tag_name":"1.0.0","assets":[]})),
        ),
        "was rolled back",
    );
    assert_eq!(fs::read(&pin).unwrap(), marker);
    assert!(!fixture
        .executables()
        .join(".yinz.yinz-update.json")
        .exists());
    refused(
        invoke(&fixture, &alias, rollback("../invalid", true)),
        "invalid update operation id",
    );
}

#[test]
fn participant_recovery_order_cli_reports_retained_receipt_after_busy_rollback() {
    let fixture = Fixture::new();
    let previous = format!("standalone-{}", operation());
    fixture.prepare(&previous);
    let recover = || String::from_utf8(fixture.success(&["update", "--recover"])).unwrap();
    let output = recover();
    assert!(
        output.contains(&format!("Recovered installation update {previous}.")),
        "{output}"
    );

    let pending = operation();
    let receipt = ParticipantReceipt::new(&fixture.binary, &fixture.data, &pending).unwrap();
    let preparing = receipt.lock(&pending).unwrap();
    let retry = || invoke(&fixture, &fixture.binary, rollback(&pending, true));
    refused(retry(), "is busy");
    drop(preparing);

    let output = recover();
    assert!(
        output.contains(&format!(
            "Installation update {previous} had no remaining files to clean up."
        )),
        "{output}"
    );
    assert!(
        output.contains("yinz update --recover --session SESSION"),
        "{output}"
    );
    assert!(!receipt.path.exists());
    assert_eq!(retry().unwrap(), "rolled_back");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(receipt.path).unwrap()).unwrap(),
        "rolled_back"
    );
}

#[test]
fn participant_recovery_order_cli_reports_resumed_terminal_cleanup() {
    for status in ["committed", "rolled_back"] {
        let fixture = Fixture::new();
        let op = operation();
        fixture.prepare(&op);
        if status == "committed" {
            Transaction::open(&fixture.binary, &fixture.data, &op)
                .unwrap()
                .publish()
                .unwrap();
        }
        let record = fixture.executables().join(".yinz.yinz-update.json");
        let mut journal: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        journal["status"] = json!(status);
        fs::write(&record, serde_json::to_vec(&journal).unwrap()).unwrap();
        let roots =
            ["binary_root", "data_root"].map(|key| Path::new(journal[key].as_str().unwrap()));
        let claim = fixture.data.join("plugins/.yinz-update-active.json");
        if status == "committed" {
            // Both generations were removed before the interruption. Releasing
            // the claim alone is still cleanup performed by this invocation.
            for root in roots {
                fs::remove_dir_all(root).unwrap();
            }
        }
        assert!(claim.exists());
        let recover = || String::from_utf8(fixture.success(&["update", "--recover"])).unwrap();
        let output = recover();
        assert!(
            output.contains(&format!("Completed cleanup for installation update {op}.")),
            "{output}"
        );
        assert!(!claim.exists() && roots.iter().all(|path| !path.exists()));
        let output = recover();
        assert!(
            output.contains(&format!(
                "Installation update {op} had no remaining files to clean up."
            )),
            "{output}"
        );
    }
}

#[test]
fn participant_retry_refuses_interrupted_staging_before_fetching_again() {
    use crate::update::transaction::Status;

    let fixture = Fixture::new();
    let op = operation();
    fixture.prepare(&op);
    let receipt = ParticipantReceipt::new(&fixture.binary, &fixture.data, &op).unwrap();
    fs::create_dir_all(receipt.path.parent().unwrap()).unwrap();
    // There is no asset to fetch. A retry that gets as far as selecting one
    // will report the wrong error and hide the required recovery step.
    let release = json!({"tag_name":"1.0.0","assets":[]});
    fs::write(&receipt.path, serde_json::to_vec(&release).unwrap()).unwrap();
    let lookup = || {
        Transaction::lookup(&fixture.binary, &fixture.data, &op)
            .unwrap()
            .unwrap()
    };
    lookup().set_status_for_test(Status::Staging).unwrap();
    refused(
        invoke(&fixture, &fixture.binary, prepare(&op, &release)),
        &format!("update preparation was interrupted; recover operation {op}"),
    );
    assert_eq!(lookup().status(), Status::Staging);
    assert_eq!(
        invoke(&fixture, &fixture.binary, rollback(&op, true)).unwrap(),
        "rolled_back"
    );
}

#[test]
fn participant_recovery_order_legacy_pin_and_committed_rollback() {
    let fixture = Fixture::new();
    let op = operation();
    fixture.prepare(&op);
    let receipt = ParticipantReceipt::new(&fixture.binary, &fixture.data, &op)
        .unwrap()
        .path;
    fs::create_dir_all(receipt.parent().unwrap()).unwrap();
    let release = json!({"tag_name":"1.0.0","assets":[]});
    let original = serde_json::to_vec(&release).unwrap();
    fs::write(&receipt, &original).unwrap();
    let call = |request| invoke(&fixture, &fixture.binary, request);
    assert_eq!(call(prepare(&op, &release)).unwrap(), "prepared");
    refused(
        call(prepare(&op, &json!({"tag_name":"2.0.0","assets":[]}))),
        "different release metadata",
    );
    assert_eq!(
        call(ParticipantRequest::Publish {
            operation: op.clone()
        })
        .unwrap(),
        "published"
    );
    assert_eq!(
        call(ParticipantRequest::Commit {
            operation: op.clone()
        })
        .unwrap(),
        "committed"
    );
    refused(call(rollback(&op, true)), "already committed");
    assert_eq!(fs::read(&receipt).unwrap(), original);
    fs::write(&receipt, br#""rolled_back""#).unwrap();
    refused(call(rollback(&op, false)), "already committed");
}

#[test]
fn participant_recovery_order_missing_pin_resumes_cleanup_before_acknowledging() {
    let fixture = Fixture::new();
    let op = operation();
    fixture.prepare(&op);
    let pin = ParticipantReceipt::new(&fixture.binary, &fixture.data, &op)
        .unwrap()
        .path;
    let record = fixture.executables().join(".yinz.yinz-update.json");
    let mut journal: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    // A participant that lost power after persisting its decision but before
    // cleanup can have its old generation and claim, without any release pin.
    journal["status"] = json!("rolled_back");
    fs::write(&record, serde_json::to_vec(&journal).unwrap()).unwrap();
    let generation = Path::new(journal["binary_root"].as_str().unwrap());
    let moved = fixture.executables().join("saved-generation");
    fs::rename(generation, &moved).unwrap();
    fs::create_dir(generation).unwrap();
    let call = || invoke(&fixture, &fixture.binary, rollback(&op, false));
    refused(call(), "refusing to remove replaced staging directory");
    let claim = fixture.data.join("plugins/.yinz-update-active.json");
    assert!(claim.exists() && !pin.exists());
    fs::remove_dir(generation).unwrap();
    fs::rename(moved, generation).unwrap();
    assert_eq!(call().unwrap(), "rolled_back");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(pin).unwrap()).unwrap(),
        "rolled_back"
    );
    assert!(!claim.exists() && !generation.exists());
}

#[test]
fn participant_recovery_order_strict_retry_checks_shared_builtin_claim() {
    let fixture = Fixture::new();
    let first = operation();
    fixture.prepare(&first);
    let retry = |unconfirmed| invoke(&fixture, &fixture.binary, rollback(&first, unconfirmed));
    assert_eq!(retry(false).unwrap(), "rolled_back");

    let second = operation();
    let other_binary = fixture.executables().join("other-yinz");
    fs::write(&other_binary, b"other executable").unwrap();
    let release = fixture.release();
    fs::write(release.join("plugins/builtins/second.scm"), b"second").unwrap();
    Transaction::prepare(&release, &other_binary, &fixture.data, &second)
        .unwrap()
        .publish()
        .unwrap();

    let plugins = fixture.data.join("plugins");
    let claim = plugins.join(".yinz-update-active.json");
    let owner = fs::read(&claim).unwrap();
    let plugin = plugins.join("builtins/second.scm");
    refused(retry(false), &format!("unfinished update {second}"));
    assert_eq!(retry(true).unwrap(), "rolled_back");
    assert_eq!(fs::read(claim).unwrap(), owner);
    assert_eq!(fs::read(&plugin).unwrap(), b"second");

    assert_eq!(
        invoke(&fixture, &other_binary, rollback(&second, false)).unwrap(),
        "rolled_back"
    );
    assert!(!plugin.exists());
    assert_eq!(retry(false).unwrap(), "rolled_back");
}

#[test]
fn participant_recovery_order_cancelled_prepare_preserves_foreign_installation() {
    let fixture = Fixture::new();
    let foreign = "standalone-foreign";
    fixture.prepare(foreign);
    let mut transaction = Transaction::open(&fixture.binary, &fixture.data, foreign).unwrap();
    transaction.publish().unwrap();
    drop(transaction);
    let op = operation();
    let call = |request| invoke(&fixture, &fixture.binary, request);
    let journal = fixture.executables().join(".yinz.yinz-update.json");
    let claim = fixture.data.join("plugins/.yinz-update-active.json");
    let original = (fs::read(&journal).unwrap(), fs::read(&claim).unwrap());
    let inodes = || {
        (
            fs::metadata(&fixture.binary).unwrap().ino(),
            fs::metadata(fixture.data.join("plugins/builtins"))
                .unwrap()
                .ino(),
        )
    };
    let published = inodes();
    assert_eq!(call(rollback(&op, true)).unwrap(), "rolled_back");
    refused(call(rollback(&op, false)), foreign);
    let receipt = ParticipantReceipt::new(&fixture.binary, &fixture.data, &op).unwrap();
    let cancelled = crate::update::transaction::recover_previous(
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
        &fixture.binary,
        &fixture.data,
        &op,
        || {
            // Probe from a fresh helper at the cancellation check itself. Moving
            // the check ahead of Location::lock would let this rollback succeed.
            refused(call(rollback(&op, true)), "installation is busy");
            receipt.pinned_release().map(|_| ())
        },
    );
    assert!(cancelled
        .unwrap_err()
        .to_string()
        .contains("was rolled back"));
    refused(
        call(prepare(&op, &json!({"tag_name":"1.0.0","assets":[]}))),
        "was rolled back",
    );
    assert_eq!(
        (fs::read(journal).unwrap(), fs::read(claim).unwrap()),
        original
    );
    assert_eq!(inodes(), published);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn participant_recovery_order_rollback_through_search_only_ancestor() {
    use std::os::unix::fs::PermissionsExt;

    let mut fixture = Fixture::new();
    let ancestor = fixture.root.path().join("search-only");
    let parent = ancestor.join("existing");
    fixture.data = parent.join("data");
    fs::create_dir_all(&fixture.data).unwrap();
    for dir in [parent.as_path(), ancestor.as_path(), fixture.root.path()] {
        File::open(dir).unwrap().sync_all().unwrap();
    }
    let op = operation();
    let receipt = ParticipantReceipt::new(&fixture.binary, &fixture.data, &op).unwrap();
    fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o300)).unwrap();
    let replies = [true, false].map(|flag| invoke(&fixture, &fixture.binary, rollback(&op, flag)));
    fs::set_permissions(&ancestor, fs::Permissions::from_mode(0o700)).unwrap();

    for reply in replies {
        assert_eq!(reply.unwrap(), "rolled_back");
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(receipt.path).unwrap()).unwrap(),
        "rolled_back"
    );
}

#[test]
fn participant_recovery_order_retries_sync_of_existing_ancestors() {
    let root = tempfile::tempdir().unwrap();
    let updates = root.path().join("data/updates");
    let operation = updates.join(operation());
    let participants = operation.join("participants");
    fs::create_dir_all(&participants).unwrap();
    let attempt = |fail| {
        let mut visited = Vec::new();
        let result = crate::live_update::sync_receipt_parents(&participants, |path, _| {
            visited.push(path.to_owned());
            if fail && path == updates {
                return Err(std::io::Error::other("injected sync failure"));
            }
            Ok(())
        });
        (result, visited)
    };
    let (failed, first) = attempt(true);
    assert!(failed.is_err());
    assert_eq!(first, [operation.clone(), updates.clone()]);
    let (retried, synced) = attempt(false);
    retried.unwrap();
    assert!(synced.starts_with(&[
        operation,
        updates,
        root.path().join("data"),
        root.path().to_owned()
    ]));
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn participant_recovery_order_prepare_survives_launcher_exit_and_cannot_restage_after_rollback() {
    use nix::{
        errno::Errno,
        poll::{poll, PollFd, PollFlags},
        sys::{
            prctl,
            signal::{kill, Signal},
            stat::Mode,
            wait::{waitpid, WaitPidFlag, WaitStatus},
        },
        unistd::{mkfifo, Pid},
    };
    use std::os::fd::AsFd;

    // The test adopts the actual helper after its launcher exits. Release the
    // version probe and reap this exact helper even if an assertion unwinds.
    struct Orphan {
        pid: Option<Pid>,
        release: File,
        was_subreaper: bool,
    }
    impl Orphan {
        fn finish(&mut self) -> WaitStatus {
            let pid = self.pid.expect("prepare helper");
            writeln!(self.release, "continue").unwrap();
            let deadline = Instant::now() + TIMEOUT;
            loop {
                match waitpid(pid, Some(WaitPidFlag::WNOHANG)) {
                    Ok(WaitStatus::StillAlive) | Err(Errno::EINTR) => {},
                    result => {
                        self.pid = None;
                        return result.unwrap();
                    },
                }
                if Instant::now() >= deadline {
                    kill(pid, Signal::SIGKILL).unwrap();
                    self.pid = None;
                    return waitpid(pid, None).unwrap();
                }
                std::thread::park_timeout(Duration::from_millis(20));
            }
        }
    }
    impl Drop for Orphan {
        fn drop(&mut self) {
            if self.pid.is_some() {
                self.finish();
            }
            prctl::set_child_subreaper(self.was_subreaper).unwrap();
        }
    }

    let fixture = Fixture::new();
    let op = operation();
    let release = source_fixture_release(&fixture, &op);
    let target = &release.source.as_ref().unwrap().artifacts[0].target;
    let archive = crate::live_update::artifacts::archive_path(&fixture.data, &op, target).unwrap();
    let release = serde_json::to_value(&release).unwrap();
    let home = fixture.root.path().join("home");
    let fifo = |name: &str| {
        let path = home.join(name);
        mkfifo(&path, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap()
    };
    let entered = fifo("entered");
    let release_probe = fifo("release");
    yinz_test_support::write_warm_script(
        &fixture.binary,
        &format!(
            r#"[ "$1" = --version ] || exit 1
if [ ! -e "$HOME/probed" ]; then
    : > "$HOME/probed"
    echo entered > "$HOME/entered"
    read -r release < "$HOME/release" || exit 1
fi
echo 'yinz {}'"#,
            yinz_runtime::consts::VERSION
        ),
    );
    let original = fs::read(&fixture.binary).unwrap();
    let builtins = fixture.data.join("plugins/builtins");
    let builtin_inode = fs::metadata(&builtins).unwrap().ino();
    fs::write(
        home.join("input"),
        serde_json::to_vec(&invocation(
            &fixture,
            &fixture.binary,
            prepare(&op, &release),
        ))
        .unwrap(),
    )
    .unwrap();
    let mut orphan = Orphan {
        pid: None,
        release: release_probe,
        was_subreaper: prctl::get_child_subreaper().unwrap(),
    };
    prctl::set_child_subreaper(true).unwrap();
    let mut launcher = fixture.isolated_command(Path::new("/bin/sh"));
    launcher
        .args([
            "-c",
            r#""$1" "$2" <input >reply 2>diagnostics & echo "$!""#,
            "launch-prepare",
        ])
        .arg(Fixture::built_binary())
        .arg(PARTICIPANT_ARG);
    let pid = command_output(&mut launcher, tempfile::tempfile().unwrap(), TIMEOUT).unwrap();
    let pid = Pid::from_raw(std::str::from_utf8(&pid).unwrap().trim().parse().unwrap());
    orphan.pid = Some(pid);
    let mut signal = [PollFd::new(entered.as_fd(), PollFlags::POLLIN)];
    assert_eq!(
        poll(
            &mut signal,
            nix::poll::PollTimeout::try_from(TIMEOUT).unwrap()
        )
        .unwrap(),
        1,
        "prepare did not reach its locked version probe"
    );
    let call = |request| invoke(&fixture, &fixture.binary, request);
    assert_prepare_busy(call(rollback(&op, true)), &op);
    let pin = ParticipantReceipt::new(&fixture.binary, &fixture.data, &op)
        .unwrap()
        .path;
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&pin).unwrap()).unwrap(),
        release
    );
    let journal = fixture.executables().join(".yinz.yinz-update.json");
    assert!(!journal.exists());
    assert_eq!(orphan.finish(), WaitStatus::Exited(pid, 0));
    let reply: Reply = serde_json::from_slice(&fs::read(home.join("reply")).unwrap()).unwrap();
    assert_eq!(reply.unwrap(), "prepared");
    let prepared: Value = serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    let assert_clean = || {
        assert_eq!(fs::read(&fixture.binary).unwrap(), original);
        assert_eq!(fs::metadata(&builtins).unwrap().ino(), builtin_inode);
        assert!(!fixture
            .data
            .join("plugins/.yinz-update-active.json")
            .exists());
        for key in ["binary_root", "data_root"] {
            assert!(!Path::new(prepared[key].as_str().unwrap()).exists());
        }
    };
    assert_eq!(call(rollback(&op, true)).unwrap(), "rolled_back");
    assert_clean();
    refused(call(prepare(&op, &release)), "was rolled back");
    assert_clean();

    // Rollback-first, with no pin or journal for this UUID. A third UUID
    // replaces the installation journal, but both prior decisions must survive.
    let cancelled = operation();
    assert_eq!(call(rollback(&cancelled, true)).unwrap(), "rolled_back");
    assert_eq!(call(rollback(&cancelled, false)).unwrap(), "rolled_back");
    let fresh = operation();
    let target = release["source"]["artifacts"][0]["target"]
        .as_str()
        .unwrap();
    for id in [&cancelled, &fresh] {
        let dest = crate::live_update::artifacts::archive_path(&fixture.data, id, target).unwrap();
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::copy(&archive, dest).unwrap();
    }
    refused(call(prepare(&cancelled, &release)), "was rolled back");
    assert_eq!(call(prepare(&fresh, &release)).unwrap(), "prepared");
    for id in [&op, &cancelled] {
        refused(call(prepare(id, &release)), "was rolled back");
    }
    assert_eq!(
        call(ParticipantRequest::Status {
            operation: fresh.clone()
        })
        .unwrap(),
        "prepared"
    );
    assert_eq!(call(rollback(&fresh, false)).unwrap(), "rolled_back");
    assert_clean();
}

#[test]
fn participant_recovery_order_preflight_refusal_and_rollback_during_preflight() {
    use interprocess::local_socket::{traits::Listener, ListenerNonblockingMode};
    let fixture = Fixture::new();
    let socket = fixture.socket();
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
    listener
        .set_nonblocking(ListenerNonblockingMode::Accept)
        .unwrap();
    for protocol in [0, yinz_types::session_update::PROTOCOL_VERSION] {
        let op = operation();
        let release = json!({"tag_name": "1.0.0", "assets": []});
        std::thread::scope(|scope| {
            let helper = scope.spawn(|| invoke(&fixture, &fixture.binary, prepare(&op, &release)));
            let deadline = Instant::now() + TIMEOUT;
            let stream = loop {
                match listener.accept() {
                    Ok(stream) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {},
                    Err(error) => panic!("accept preflight probe: {error}"),
                }
                assert!(
                    Instant::now() < deadline && !helper.is_finished(),
                    "missing capability probe"
                );
                std::thread::park_timeout(Duration::from_millis(10));
            };
            assert!(!fixture.data.join("updates").join(&op).exists());
            if protocol != 0 {
                // Prepare passed its early cancellation check but has no receipt lock yet.
                assert_eq!(
                    invoke(&fixture, &fixture.binary, rollback(&op, true)).unwrap(),
                    "rolled_back"
                );
            }
            super::super::reply_to_session_probe(stream, protocol);
            let outcome = helper.join().unwrap();
            if protocol == 0 {
                refused(outcome, "uses an older server");
                assert!(!fixture.data.join("updates").join(&op).exists());
            } else {
                refused(outcome, "was rolled back");
                assert!(!fixture
                    .executables()
                    .join(".yinz.yinz-update.json")
                    .exists());
            }
        });
    }
}

/// The server host prints a command, and the user runs it as it is on the other host.
#[test]
fn participant_recovery_order_printed_command_settles_the_other_installation() {
    use crate::live_update::journal::{
        Journal, Participant, ParticipantState, Phase, Route, Store,
    };
    for committed in [true, false] {
        let (server, client) = (Fixture::new(), Fixture::new());
        let op = operation();
        let before = fs::metadata(&client.binary).unwrap().ino();
        client.prepare(&op);
        Transaction::open(&client.binary, &client.data, &op)
            .unwrap()
            .publish()
            .unwrap();
        let mut installation: Installation = serde_json::from_value(
            crate::live_update::participate(
                &yinz_runtime::RuntimePaths::from_process().unwrap(),
                invocation(&client, &client.binary, ParticipantRequest::Inventory),
            )
            .unwrap(),
        )
        .unwrap();
        installation.host = "other-host".into();
        let socket = server.socket();
        yinz_runtime::shared::ensure_secure_dir(socket.parent().unwrap()).unwrap();
        let mut store = Store::open(&socket, &server.data, &op).unwrap();
        let owed = Participant {
            installation,
            route: Route::Client(yinz_types::data::ClientId::new(7)),
            state: ParticipantState::Published,
        };
        let journal: &mut Journal = &mut store.journal;
        if committed {
            journal.handoff_committed = true;
            journal.commit_pending.push(owed);
        } else {
            journal.left_behind.push(owed);
        }
        let phase = if committed {
            Phase::Complete
        } else {
            Phase::Failed
        };
        store.phase(phase).unwrap();
        drop(store);

        let output = server.success(&["update", "--recover", "--session", SESSION]);
        let output = String::from_utf8(output).unwrap();
        let command = output
            .lines()
            .find_map(|line| line.split_once(".update-host-id: "))
            .unwrap_or_else(|| panic!("{output}"))
            .1;
        for _ in 0..2 {
            let result = client
                .isolated_command(Path::new("/bin/sh"))
                .args(["-c", command])
                .output()
                .unwrap();
            assert!(result.status.success(), "{command}: {result:?}");
        }
        let kept = fs::metadata(&client.binary).unwrap().ino() != before;
        assert_eq!(kept, committed);
        // Another update can have the installation now.
        fs::remove_dir_all(client.release()).unwrap();
        client.prepare(&operation());
    }
}
