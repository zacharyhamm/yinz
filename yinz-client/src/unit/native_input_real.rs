//! Real-exec checks of the native resume-input contract with independent processes.
//!
//! Each test copies the `native_input_fixture` example into private directories as distinct
//! forward and rollback executables, so their pinned identities differ. A launcher process
//! adopts the record, authorizes an attempt, probes and execs a pinned copy, which then runs the
//! shared `resume::entry` with the production argv and a fixture callback. Waits follow pipe
//! output and process exit, never sleeps.
use super::*;
use std::{
    collections::BTreeMap,
    fs::Permissions,
    io::{BufRead, BufReader, Read},
    os::unix::fs::PermissionsExt,
    process::{Child, ChildStdin, ExitStatus},
    sync::atomic::{AtomicUsize, Ordering},
};
use yinz_test_support::{copy_executable, default_timeout, SyncedFixture, Watched};
use yinz_types::session_update::ServerIdentity;

const EOF: &str = "<eof>";

fn fixture_binary() -> PathBuf {
    let example = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("target/debug/examples/native_input_fixture");
    assert!(
        example.is_file(),
        "build the fixture with cargo build -p yinz-client --example native_input_fixture, or use cargo x test -p yinz-client"
    );
    example
}

fn operation() -> uuid::Uuid {
    uuid::Uuid::from_u128(0x361_0001)
}

const CLIENT: u32 = 11;

fn grant(generation: u32, instance: &str) -> update_client::NativeClaim {
    update_client::NativeClaim {
        attempt: uuid::Uuid::from_u128(u128::from(generation) << 32 | instance.len() as u128),
        generation,
        destination: ServerIdentity {
            server_pid: 4242,
            server_instance: instance.into(),
        },
    }
}

fn private_dir(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, Permissions::from_mode(0o700)).unwrap();
    path.to_owned()
}

struct Harness {
    root: SyncedFixture,
    forward: PathBuf,
    rollback: PathBuf,
    launcher: PathBuf,
    side_effect: PathBuf,
    plans: AtomicUsize,
}

impl Harness {
    fn new() -> Self {
        // Three debug executables per test can fill a shared /tmp. These are not small, but the
        // runner offers its memory directory only where there is room for them.
        let root = SyncedFixture::with_prefix("yni-").unwrap();
        let built = fixture_binary();
        let copy = |name: &str| {
            let directory = private_dir(&root.path().join(format!("bin-{name}")));
            let path = directory.join("native_input_fixture");
            copy_executable(&built, &path);
            path
        };
        let forward = copy("forward");
        let rollback = copy("rollback");
        let launcher = copy("launcher");
        for directory in [
            "home", "tmp", "config", "data", "cache", "runtime", "records", "plans",
        ] {
            private_dir(&root.path().join(directory));
        }
        let side_effect = root.path().join("side-effect.json");
        let harness = Self {
            root,
            forward,
            rollback,
            launcher,
            side_effect,
            plans: AtomicUsize::new(0),
        };
        // Warm each copy: a first exec can be slow, and the probe is what a launcher runs.
        for executable in [&harness.forward, &harness.rollback, &harness.launcher] {
            let output = harness
                .command(executable)
                .arg(update_client::NATIVE_INPUT_SUPPORT_ARG)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
        }
        harness
    }

    fn executables(&self) -> Executables {
        Executables {
            forward: ExecutableIdentity::of_path(&self.forward).unwrap(),
            rollback: ExecutableIdentity::of_path(&self.rollback).unwrap(),
        }
    }

    fn create_record(&self) -> PathBuf {
        BoundRecord::create_in(
            &self.root.path().join("records"),
            operation(),
            ClientId::new(CLIENT),
            self.executables(),
            &serde_json::json!({"text": "verified state"}),
        )
        .unwrap()
        .hand_off()
    }

    fn adopt(&self, record: &Path) -> BoundRecord {
        BoundRecord::adopt(record, operation(), ClientId::new(CLIENT)).unwrap()
    }

    fn write_plan(&self, value: serde_json::Value) -> PathBuf {
        let index = self.plans.fetch_add(1, Ordering::Relaxed);
        let path = self.root.path().join(format!("plans/{index}.json"));
        std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        path
    }

    fn command(&self, executable: &Path) -> Command {
        let mut command = Command::new(executable);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default());
        for (key, directory) in [
            ("HOME", "home"),
            ("TMPDIR", "tmp"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            command.env(key, self.root.path().join(directory));
        }
        command.current_dir(self.root.path().join("home"));
        command
    }

    fn with_callback(&self, command: &mut Command, action: &str) {
        let plan = self.write_plan(serde_json::json!({
            "side_effect": self.side_effect,
            "action": action,
        }));
        command.env("YINZ_TEST_NATIVE_INPUT_FIXTURE", plan);
    }

    fn launch(
        &self,
        record: &Path,
        direction: Direction,
        grant: &update_client::NativeClaim,
        action: &str,
        pause_before_exec: bool,
    ) -> Running {
        let executable = match direction {
            Direction::Forward => &self.forward,
            Direction::Rollback => &self.rollback,
        };
        let plan = self.write_plan(serde_json::json!({
            "record": record,
            "operation": operation(),
            "source_client": CLIENT,
            "direction": direction,
            "grant": grant,
            "executable": executable,
            "pause_before_exec": pause_before_exec,
        }));
        let mut command = self.command(&self.launcher);
        command.arg("fixture-launch").arg(plan);
        self.with_callback(&mut command, action);
        Running::start(command)
    }

    /// Run a pinned copy directly with explicit entry arguments, as a stale or confused
    /// launcher would.
    fn entry(&self, executable: &Path, path: &Path, ticket: &AttemptTicket) -> Running {
        let mut command = self.command(executable);
        command
            .arg(update_client::RESUME_ARG)
            .arg(path)
            .args(ticket.entry_args());
        self.with_callback(&mut command, "consume_exit");
        Running::start(command)
    }

    fn side_effect(&self) -> Option<serde_json::Value> {
        std::fs::read(&self.side_effect)
            .ok()
            .map(|bytes| serde_json::from_slice(&bytes).unwrap())
    }

    fn clear_side_effect(&self) {
        let _ = std::fs::remove_file(&self.side_effect);
    }
}

/// Entry names, inodes and bytes of a record directory.
fn snapshot(record: &Path) -> BTreeMap<String, (u64, Vec<u8>)> {
    let Ok(entries) = std::fs::read_dir(record.parent().unwrap()) else {
        return BTreeMap::new();
    };
    entries
        .map(|entry| {
            let entry = entry.unwrap();
            let metadata = entry.path().symlink_metadata().unwrap();
            (
                entry.file_name().to_string_lossy().into_owned(),
                (metadata.ino(), std::fs::read(entry.path()).unwrap()),
            )
        })
        .collect()
}

fn names(record: &Path) -> Vec<String> {
    snapshot(record).into_keys().collect()
}

fn ticket_for(
    record: &Path,
    direction: Direction,
    grant: &update_client::NativeClaim,
) -> AttemptTicket {
    let attempt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(record.with_file_name(ATTEMPT_FILE)).unwrap())
            .unwrap();
    AttemptTicket {
        direction,
        sequence: attempt["sequence"].as_u64().unwrap(),
        fingerprint: grant.fingerprint(),
    }
}

struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Watched<Vec<String>>,
    stderr: Watched<Option<String>>,
}

impl Running {
    fn start(mut command: Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = Watched::new(Vec::new());
        let stdout = child.stdout.take().unwrap();
        let sink = lines.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                sink.lock().push(line);
            }
            sink.lock().push(EOF.to_owned());
        });
        let stderr = Watched::new(None);
        let mut pipe = child.stderr.take().unwrap();
        let sink = stderr.clone();
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            *sink.lock() = Some(text);
        });
        let stdin = child.stdin.take();
        Self {
            child,
            stdin,
            lines,
            stderr,
        }
    }

    /// Wait for the first line starting with `prefix`. Fails at once if output ends first.
    fn wait_line(&self, prefix: &str) -> String {
        let found = self.lines.wait_until_described(
            &format!("a fixture line starting with {prefix:?}"),
            default_timeout(),
            |lines| {
                lines
                    .iter()
                    .find(|line| line.starts_with(prefix))
                    .cloned()
                    .map(Ok)
                    .or_else(|| lines.last().filter(|line| *line == EOF).map(|_| Err(())))
            },
            |lines| format!("{lines:?}"),
        );
        found.unwrap_or_else(|()| {
            panic!(
                "fixture output ended without {prefix:?}: {:?}\nstderr: {}",
                self.lines.get(),
                self.stderr_text()
            )
        })
    }

    fn stderr_text(&self) -> String {
        self.stderr
            .wait_until("fixture stderr to close", default_timeout(), Clone::clone)
    }

    fn send(&mut self) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(b"x").unwrap();
        stdin.flush().unwrap();
    }

    fn alive(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// Close stdin and wait for exit, returning the status and every stdout line.
    fn finish(mut self) -> (ExitStatus, Vec<String>, String) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        self.lines
            .wait_until("fixture stdout to close", default_timeout(), |lines| {
                (lines.last().map(String::as_str) == Some(EOF)).then_some(())
            });
        let stderr = self.stderr_text();
        (status, self.lines.get(), stderr)
    }

    fn kill(mut self) -> ExitStatus {
        self.child.kill().unwrap();
        let status = self.child.wait().unwrap();
        drop(self.stdin.take());
        status
    }
}

fn expect_refusal(running: Running, code: &str) {
    let line = running.wait_line("refused ");
    let (status, lines, stderr) = running.finish();
    assert_eq!(line, format!("refused {code}"), "{lines:?}\n{stderr}");
    // The production stderr report carries the same stable token on its own line, and an
    // untyped failure ("error" here) carries none.
    let codes: Vec<_> = stderr
        .lines()
        .filter_map(|line| line.strip_prefix(ENTRY_CODE_PREFIX))
        .collect();
    let expected: &[&str] = if code == "error" { &[] } else { &[code] };
    assert_eq!(codes, expected, "{stderr}");
    assert!(!status.success());
}

#[test]
fn native_input_real_forward_admission_execs_the_pinned_entry() {
    let harness = Harness::new();
    let record = harness.create_record();
    let launch = harness.launch(
        &record,
        Direction::Forward,
        &grant(1, "d"),
        "consume_exit",
        false,
    );
    assert_eq!(launch.wait_line("authorized"), "authorized 1");
    launch.wait_line("probed");
    assert_eq!(launch.wait_line("admitted"), "admitted original forward 1");
    launch.wait_line("consumed original");
    let (status, lines, stderr) = launch.finish();
    assert!(status.success(), "{lines:?}\n{stderr}");
    let effect = harness.side_effect().unwrap();
    assert_eq!(effect["state"]["text"], "verified state");
    assert_eq!(effect["role"], "original");
    assert_eq!(
        names(&record),
        [ATTEMPT_FILE, BACKUP_FILE, MARKER_FILE].map(String::from)
    );
}

#[test]
fn native_input_real_exec_failure_before_a_first_claim_keeps_the_record() {
    let harness = Harness::new();
    let record = harness.create_record();
    let mut launch = harness.launch(
        &record,
        Direction::Forward,
        &grant(1, "d"),
        "consume_exit",
        true,
    );
    launch.wait_line("probed");
    // Same identity, but execve now fails with EACCES after the probe passed.
    std::fs::set_permissions(&harness.forward, Permissions::from_mode(0o600)).unwrap();
    let before = snapshot(&record);
    launch.send();
    assert_eq!(launch.wait_line("exec-failed"), "exec-failed exec-failed");
    assert_eq!(snapshot(&record), before);
    assert!(harness.side_effect().is_none());
    std::fs::set_permissions(&harness.forward, Permissions::from_mode(0o755)).unwrap();
    launch.send();
    assert_eq!(launch.wait_line("admitted"), "admitted original forward 1");
    let (status, lines, stderr) = launch.finish();
    assert!(status.success(), "{lines:?}\n{stderr}");

    // A file replaced at the pinned path is refused before execve.
    harness.clear_side_effect();
    let record = harness.create_record();
    let replacement = harness.forward.with_file_name("replacement");
    copy_executable(&harness.forward, &replacement);
    std::fs::rename(&replacement, &harness.forward).unwrap();
    let launch = harness.launch(
        &record,
        Direction::Forward,
        &grant(1, "d"),
        "consume_exit",
        false,
    );
    launch.wait_line("probed");
    let before = snapshot(&record);
    assert_eq!(
        launch.wait_line("exec-failed"),
        "exec-failed identity-mismatch"
    );
    let (status, _, _) = launch.finish();
    assert!(!status.success());
    assert_eq!(snapshot(&record), before);
    assert!(harness.side_effect().is_none());
}

#[test]
fn native_input_real_stale_and_wrong_inputs_are_refused_untouched() {
    let harness = Harness::new();
    let record = harness.create_record();
    let mut launcher = harness.adopt(&record);
    let first = launcher
        .authorize(Direction::Forward, &grant(1, "d"))
        .unwrap();
    let second = launcher
        .authorize(Direction::Forward, &grant(2, "d"))
        .unwrap();
    let before = snapshot(&record);
    // A superseded attempt: an older sequence, or the current sequence with an older grant.
    expect_refusal(
        harness.entry(&harness.forward, &record, &first),
        "stale-attempt",
    );
    let superseded = AttemptTicket {
        fingerprint: first.fingerprint.clone(),
        ..second.clone()
    };
    expect_refusal(
        harness.entry(&harness.forward, &record, &superseded),
        "stale-attempt",
    );
    // The rollback executable is not the one bound for the forward direction.
    expect_refusal(
        harness.entry(&harness.rollback, &record, &second),
        "binding-mismatch",
    );
    // The backup passed as the original.
    expect_refusal(
        harness.entry(
            &harness.forward,
            &record.with_file_name(BACKUP_FILE),
            &second,
        ),
        "unsupported-entry",
    );
    assert_eq!(snapshot(&record), before);
    assert!(harness.side_effect().is_none());
    // The current attempt is still admitted.
    let running = harness.entry(&harness.forward, &record, &second);
    assert_eq!(running.wait_line("admitted"), "admitted original forward 2");
    assert!(running.finish().0.success());
}

#[test]
fn native_input_real_live_lock_handback() {
    let harness = Harness::new();
    let record = harness.create_record();
    let mut holder = harness.launch(
        &record,
        Direction::Forward,
        &grant(1, "d"),
        "hold_until_revoked",
        false,
    );
    holder.wait_line("holding original");
    // The recovery launch authorizes a newer attempt, which revokes the holder's authority,
    // but cannot claim the backup while the holder lives.
    harness.clear_side_effect();
    let busy = harness.launch(
        &record,
        Direction::Rollback,
        &grant(2, "d"),
        "consume_exit",
        false,
    );
    assert_eq!(busy.wait_line("authorized"), "authorized 2");
    expect_refusal(busy, "busy");
    assert!(harness.side_effect().is_none());
    assert!(holder.alive());
    holder.send();
    assert_eq!(holder.wait_line("authority"), "authority false");
    assert_eq!(holder.wait_line("relinquished"), "relinquished Backup");
    assert!(holder.alive());
    let next = harness.launch(
        &record,
        Direction::Rollback,
        &grant(3, "d"),
        "consume_exit",
        false,
    );
    assert_eq!(next.wait_line("admitted"), "admitted backup rollback 3");
    let (status, lines, stderr) = next.finish();
    assert!(status.success(), "{lines:?}\n{stderr}");
    assert!(holder.alive());
    let (status, lines, stderr) = holder.finish();
    assert!(status.success(), "{lines:?}\n{stderr}");
}

#[test]
fn native_input_real_abrupt_holder_death_releases_the_claim() {
    let harness = Harness::new();
    let record = harness.create_record();
    let holder = harness.launch(
        &record,
        Direction::Forward,
        &grant(1, "d"),
        "spawn_sleep_and_wait",
        false,
    );
    let helper: u32 = holder
        .wait_line("child ")
        .trim_start_matches("child ")
        .parse()
        .unwrap();
    let helper_alive = || {
        std::fs::read_to_string(format!("/proc/{helper}/stat")).is_ok_and(|stat| {
            !stat
                .rsplit(')')
                .next()
                .unwrap_or("")
                .trim_start()
                .starts_with('Z')
        })
    };
    expect_refusal(
        harness.launch(
            &record,
            Direction::Forward,
            &grant(2, "d"),
            "consume_exit",
            false,
        ),
        "busy",
    );
    assert!(!holder.kill().success());
    assert!(helper_alive(), "the helper must outlive its killed holder");
    harness.clear_side_effect();
    let next = harness.launch(
        &record,
        Direction::Forward,
        &grant(3, "d"),
        "consume_exit",
        false,
    );
    assert_eq!(next.wait_line("admitted"), "admitted original forward 3");
    let (status, lines, stderr) = next.finish();
    assert!(status.success(), "{lines:?}\n{stderr}");
    assert!(
        helper_alive(),
        "the next claim succeeded while the helper still lived"
    );
    let _ = Command::new("kill")
        .arg("-9")
        .arg(helper.to_string())
        .status();
}

#[test]
fn native_input_real_rollback_recovery_opens_the_verified_backup() {
    let harness = Harness::new();
    let record = harness.create_record();
    let first_grant = grant(1, "d");
    let aborted = harness.launch(
        &record,
        Direction::Rollback,
        &first_grant,
        "consume_kill",
        false,
    );
    aborted.wait_line("consumed original");
    let (status, _, _) = aborted.finish();
    assert!(!status.success());
    assert_eq!(
        names(&record),
        [ATTEMPT_FILE, BACKUP_FILE, MARKER_FILE].map(String::from)
    );
    let first = ticket_for(&record, Direction::Rollback, &first_grant);
    assert_eq!(first.sequence, 1);

    // The dead attempt's own relaunch must authorize a newer attempt first.
    harness.clear_side_effect();
    let before = snapshot(&record);
    expect_refusal(
        harness.entry(&harness.rollback, &record, &first),
        "already-consumed-by-attempt",
    );
    assert_eq!(snapshot(&record), before);
    assert!(harness.side_effect().is_none());

    // A re-issued grant from the same destination (generation + 1) opens the backup.
    let recovery = harness.launch(
        &record,
        Direction::Rollback,
        &grant(2, "d"),
        "consume_exit",
        false,
    );
    assert_eq!(recovery.wait_line("admitted"), "admitted backup rollback 2");
    assert!(recovery.finish().0.success());
    assert_eq!(
        harness.side_effect().unwrap()["state"]["text"],
        "verified state"
    );
    let before = snapshot(&record);
    expect_refusal(
        harness.entry(&harness.rollback, &record, &first),
        "stale-attempt",
    );
    assert_eq!(snapshot(&record), before);

    // A grant from another destination counts its own generations: a lower generation there
    // still authorizes the next recovery attempt.
    let other = harness.launch(
        &record,
        Direction::Rollback,
        &grant(1, "other-destination"),
        "consume_retire",
        false,
    );
    assert_eq!(other.wait_line("admitted"), "admitted backup rollback 3");
    assert!(other
        .wait_line("retired")
        .starts_with("retired complete=true"));
    assert!(other.finish().0.success());
    assert!(!record.parent().unwrap().exists());
}

#[test]
fn native_input_real_lost_reply_and_retry_at_the_recovery_boundary() {
    let harness = Harness::new();
    let record = harness.create_record();
    let forward_grant = grant(1, "d");
    let forward = harness.launch(
        &record,
        Direction::Forward,
        &forward_grant,
        "consume_exit",
        false,
    );
    forward.wait_line("consumed original");
    assert!(forward.finish().0.success());
    // The reply was lost: relaunching the same attempt changes nothing.
    let ticket = ticket_for(&record, Direction::Forward, &forward_grant);
    let before = snapshot(&record);
    harness.clear_side_effect();
    for _ in 0..2 {
        expect_refusal(
            harness.entry(&harness.forward, &record, &ticket),
            "already-consumed-by-attempt",
        );
    }
    assert_eq!(snapshot(&record), before);
    assert!(harness.side_effect().is_none());

    // Recovery admits and retires the backup with explicit outcomes.
    let recovery = harness.launch(
        &record,
        Direction::Rollback,
        &grant(2, "d"),
        "consume_retire",
        false,
    );
    let retired = recovery.wait_line("retired");
    assert!(retired.contains("complete=true"), "{retired}");
    for removed in [
        "backup: Removed",
        "marker: Removed",
        "attempt: Removed",
        "directory: Removed",
    ] {
        assert!(retired.contains(removed), "{retired}");
    }
    assert!(recovery.finish().0.success());
    // Retrying after retire is a failure, never a claim, and cleanup reports the absence.
    harness.clear_side_effect();
    let rollback = AttemptTicket {
        direction: Direction::Rollback,
        sequence: 2,
        fingerprint: grant(2, "d").fingerprint(),
    };
    expect_refusal(
        harness.entry(&harness.rollback, &record, &rollback),
        "error",
    );
    assert!(harness.side_effect().is_none());
    assert_eq!(
        discard_unclaimed(&record).unwrap(),
        CleanupOutcome::absent()
    );
}
