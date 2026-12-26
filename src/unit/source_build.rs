use super::*;

fn repository(root: &Path) {
    git(root, &["init", "--initial-branch=main"]).unwrap();
    git(root, &["config", "user.name", "Source test"]).unwrap();
    git(root, &["config", "commit.gpgsign", "false"]).unwrap();
    git(root, &["config", "core.hooksPath", "/dev/null"]).unwrap();
    git(root, &["config", "user.email", "source@example.invalid"]).unwrap();
    git(
        root,
        &[
            "remote",
            "add",
            "origin",
            "git@github.com:zacharyhamm/yinz.git",
        ],
    )
    .unwrap();
    fs::write(root.join("source"), "committed\n").unwrap();
    git(root, &["add", "source"]).unwrap();
    git(root, &["commit", "-m", "source"]).unwrap();
}

#[test]
fn source_main_is_found_through_a_linked_feature_worktree() {
    let directory = tempfile::tempdir().unwrap();
    let main = directory.path().join("main");
    fs::create_dir(&main).unwrap();
    repository(&main);
    let feature = directory.path().join("feature");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            feature.to_str().unwrap(),
        ],
    )
    .unwrap();
    let (actual, commit) = main_checkout(&feature).unwrap();
    assert_eq!(actual, main.canonicalize().unwrap());
    assert_eq!(commit, git(&main, &["rev-parse", "HEAD"]).unwrap().trim());
    fs::write(main.join("source"), "dirty\n").unwrap();
    assert!(main_checkout(&feature)
        .unwrap_err()
        .to_string()
        .contains("dirty"));
}

#[test]
fn source_main_refuses_missing_checkout_and_changed_origin() {
    let directory = tempfile::tempdir().unwrap();
    repository(directory.path());
    git(directory.path(), &["checkout", "-b", "feature"]).unwrap();
    assert!(main_checkout(directory.path())
        .unwrap_err()
        .to_string()
        .contains("checked out"));
    git(directory.path(), &["checkout", "main"]).unwrap();
    git(
        directory.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/someone/yinz",
        ],
    )
    .unwrap();
    assert!(main_checkout(directory.path())
        .unwrap_err()
        .to_string()
        .contains("no longer points"));
}

#[test]
fn source_targets_deduplicate_and_refuse_unsupported_participants() {
    assert_eq!(
        targets(&[
            "aarch64-unknown-linux-gnu".into(),
            "x86_64-unknown-linux-gnu".into(),
            "aarch64-unknown-linux-gnu".into()
        ])
        .unwrap(),
        vec!["aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"]
    );
    for target in [
        "aarch64-apple-darwin",
        "i686-unknown-linux-gnu",
        "../escape",
    ] {
        assert!(targets(&[target.into()]).is_err());
    }
    assert!(targets(&[]).is_err());
}

#[test]
fn archived_source_stays_at_the_pinned_commit_after_main_advances() {
    let directory = tempfile::tempdir().unwrap();
    repository(directory.path());
    let (_, commit) = main_checkout(directory.path()).unwrap();
    fs::write(directory.path().join("source"), "later main\n").unwrap();
    git(directory.path(), &["commit", "-am", "later"]).unwrap();
    let archive = directory.path().join("pinned.tar");
    output(
        Command::new("git")
            .arg("-C")
            .arg(directory.path())
            .args(["archive", "--format=tar", "--output"])
            .arg(&archive)
            .arg(commit),
    )
    .unwrap();
    let snapshot = tempfile::tempdir().unwrap();
    tar::Archive::new(fs::File::open(archive).unwrap())
        .unpack(snapshot.path())
        .unwrap();
    assert_eq!(
        fs::read_to_string(snapshot.path().join("source")).unwrap(),
        "committed\n"
    );
    assert!(!snapshot.path().join("target").exists());
}

#[test]
fn closed_build_pane_takes_precedence_over_a_racing_worker_receipt() {
    for success in [true, false] {
        let receipt =
            serde_json::json!({"success":success,"error":"source build interrupted by SIGHUP"});
        let error = validate_result(&receipt, false, Path::new("build.log")).unwrap_err();
        assert!(error.to_string().contains("was closed"));
        assert!(!error.to_string().contains("pane and log retained"));
    }
    let receipt = serde_json::json!({"success":false,"error":"compiler failed"});
    assert!(validate_result(&receipt, true, Path::new("build.log"))
        .unwrap_err()
        .to_string()
        .contains("compiler failed; pane and log retained"));
}

#[test]
fn source_retry_keeps_pinned_targets_after_a_client_disconnects() {
    let original = targets(&[
        "x86_64-unknown-linux-gnu".into(),
        "aarch64-unknown-linux-gnu".into(),
    ])
    .unwrap();
    let remaining = targets(&["x86_64-unknown-linux-gnu".into()]).unwrap();
    assert_eq!(
        retain_pinned_targets(&original, &remaining).unwrap(),
        original
    );
    assert_eq!(
        retain_pinned_targets(&original, &original).unwrap(),
        original
    );
    assert_eq!(retain_pinned_targets(&[], &remaining).unwrap(), remaining);
    assert!(retain_pinned_targets(&remaining, &original)
        .unwrap_err()
        .to_string()
        .contains("unbuilt source target"));
}

/// `/proc` with a few processes of this user and one that belongs to root.
#[derive(Clone, Default)]
struct FakeProcesses {
    unlisted: bool,
    processes: BTreeMap<u32, FakeProcess>,
}

#[derive(Clone)]
struct FakeProcess {
    status: Result<String, i32>,
    arguments: Result<&'static [u8], i32>,
    directory: Result<PathBuf, i32>,
}

impl FakeProcess {
    fn idle(uid: u32) -> Self {
        Self {
            status: Ok(format!(
                "Name:\tprocess\nState:\tS (sleeping)\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n"
            )),
            arguments: Ok(b"process\0argument\0"),
            directory: Ok("/elsewhere".into()),
        }
    }
}

impl FakeProcesses {
    fn ask<T: Clone>(
        &self,
        pid: u32,
        field: impl Fn(&FakeProcess) -> &Result<T, i32>,
    ) -> std::io::Result<T> {
        let process = self.processes.get(&pid).ok_or(nix::libc::ENOENT);
        process
            .and_then(|process| field(process).clone())
            .map_err(std::io::Error::from_raw_os_error)
    }
}

impl Processes for FakeProcesses {
    fn list(&self) -> std::io::Result<Vec<u32>> {
        if self.unlisted {
            return Err(std::io::Error::from_raw_os_error(nix::libc::EACCES));
        }
        // The last one is gone before it can be looked at.
        Ok(self.processes.keys().copied().chain([999_999]).collect())
    }
    fn status(&self, pid: u32) -> std::io::Result<String> {
        self.ask(pid, |process| &process.status)
    }
    fn arguments(&self, pid: u32) -> std::io::Result<Vec<u8>> {
        self.ask(pid, |process| &process.arguments)
            .map(<[u8]>::to_vec)
    }
    fn directory(&self, pid: u32) -> std::io::Result<PathBuf> {
        self.ask(pid, |process| &process.directory)
    }
}

/// `None` stands for a scan that cannot tell.
#[test]
fn the_scan_for_a_build_judges_only_processes_of_this_user() {
    use nix::libc::{EACCES, EIO, ENOENT, ESRCH};
    let build = Path::new("/data/updates/operation/source");
    let user = nix::unistd::getuid().as_raw();
    let own = || FakeProcess::idle(user);
    let worker: &[u8] = b"python3\0build.py\0/data/updates/operation/source/build.json\0";
    let zombie = Ok(format!("State:\tZ (zombie)\nUid:\t{user}\t0\t0\t0\n"));
    let cases: Vec<(&str, FakeProcess, Option<Worker>)> = vec![
        ("unrelated", own(), Some(Worker::Dead)),
        (
            "the process of another user",
            FakeProcess {
                arguments: Err(EIO),
                directory: Err(EIO),
                ..FakeProcess::idle(user + 1)
            },
            Some(Worker::Dead),
        ),
        (
            "one whose directory is refused",
            FakeProcess {
                directory: Err(EACCES),
                ..own()
            },
            Some(Worker::Dead),
        ),
        (
            "the worker, though its directory is refused",
            FakeProcess {
                arguments: Ok(worker),
                directory: Err(EACCES),
                ..own()
            },
            Some(Worker::Alive(7)),
        ),
        (
            "the compiler",
            FakeProcess {
                directory: Ok(build.join("checkout/yinz-core")),
                ..own()
            },
            Some(Worker::Alive(7)),
        ),
        (
            "a zombie",
            FakeProcess {
                status: zombie,
                arguments: Err(EIO),
                ..own()
            },
            Some(Worker::Dead),
        ),
        (
            "one that vanishes",
            FakeProcess {
                arguments: Err(ESRCH),
                ..own()
            },
            Some(Worker::Dead),
        ),
        (
            "one that vanishes later",
            FakeProcess {
                directory: Err(ENOENT),
                ..own()
            },
            Some(Worker::Dead),
        ),
        (
            "unreadable arguments",
            FakeProcess {
                arguments: Err(EACCES),
                ..own()
            },
            None,
        ),
        (
            "an unreadable status",
            FakeProcess {
                status: Err(EACCES),
                ..own()
            },
            None,
        ),
        (
            "a directory that fails to be read",
            FakeProcess {
                directory: Err(EIO),
                ..own()
            },
            None,
        ),
    ];
    for (name, process, expected) in cases {
        let processes = FakeProcesses {
            unlisted: false,
            processes: BTreeMap::from([(7, process)]),
        };
        assert_eq!(find_worker(&processes, build).ok(), expected, "{name}");
    }
    let unlisted = FakeProcesses {
        unlisted: true,
        ..Default::default()
    };
    find_worker(&unlisted, build).unwrap_err();
}

/// The host runs processes of other users, and own ones that refuse to name their directory.
#[cfg(target_os = "linux")]
#[test]
fn the_scan_of_this_host_finds_a_build_only_while_it_runs() {
    let build = tempfile::tempdir().unwrap();
    let directory = build.path().canonicalize().unwrap();
    fs::create_dir(directory.join("checkout")).unwrap();
    assert_eq!(find_worker(&ProcFs, &directory).unwrap(), Worker::Dead);
    let mut compiler = Command::new("/bin/cat")
        .current_dir(directory.join("checkout"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(
        find_worker(&ProcFs, &directory).unwrap(),
        Worker::Alive(compiler.id())
    );
    drop(compiler.stdin.take());
    compiler.wait().unwrap();
    assert_eq!(find_worker(&ProcFs, &directory).unwrap(), Worker::Dead);
}

/// The pane of a dead session can start its worker after the update has ended.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_that_starts_after_its_build_was_given_up_builds_nothing() {
    let build = tempfile::tempdir().unwrap();
    let directory = build.path();
    fs::write(
        directory.join("build.py"),
        include_str!("../live_update/source_build.py"),
    )
    .unwrap();
    fs::write(directory.join("build.json"), "{}").unwrap();
    let stopped = prove_stopped(directory, "operation").unwrap();
    let worker = Command::new("python3")
        .arg(directory.join("build.py"))
        .arg(directory.join("build.json"))
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // It waits for the lock, or takes it once the marker is there.
    stopped.abandon().unwrap();
    drop(stopped);
    let output = worker.wait_with_output().unwrap();
    assert!(!output.status.success());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(
        message.contains("This source update has ended"),
        "{message}"
    );
    assert!(!directory.join("result.json").exists());
    assert!(!directory.join("worker.json").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn a_worker_owns_its_build_for_as_long_as_it_runs() {
    use std::io::{BufRead, BufReader};
    let build = tempfile::tempdir().unwrap();
    let directory = build.path();
    fs::write(
        directory.join("build.py"),
        include_str!("../live_update/source_build.py"),
    )
    .unwrap();
    // `-c` instead of the record's path, by which the scan would find it without the lock.
    let mut worker = Command::new("python3")
        .args([
            "-c",
            "import build, pathlib, sys; lock = build.own(pathlib.Path('.')); print('owned', \
             flush=True); sys.stdin.read()",
        ])
        .current_dir(directory)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut owned = String::new();
    BufReader::new(worker.stdout.take().unwrap())
        .read_line(&mut owned)
        .unwrap();
    assert_eq!(owned, "owned\n");
    let error = format!("{:#}", prove_stopped(directory, "operation").unwrap_err());
    let expected = format!("is still running as process {}", worker.id());
    assert!(error.contains(&expected), "{error}");
    drop(worker.stdin.take());
    assert!(worker.wait().unwrap().success());
    prove_stopped(directory, "operation").unwrap();
}
