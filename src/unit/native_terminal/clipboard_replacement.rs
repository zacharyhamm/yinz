//! #333: the same Linux clipboard publisher survives a native executable replacement or
//! rollback, on private headless desktops. A source window (the `clipboard_lease_fixture`
//! example) copies through the real publisher (the `yinz` binary), prepares the lease, writes
//! #361's bound record and execs a pinned copy of the fixture; the replacement claims,
//! consumes and activates the lease. The test plays the restart coordinator through
//! `BoundRecord::adopt` and `authorize`, and observes the desktop as independent clients.
//!
//! The windows are the production `Clipboard` and publisher controller driven without a GPU
//! surface, bound to a real connection to the fixture display.
//!
//! Run with:
//! `cargo x test -- -p yinz --run-ignored only
//!  -E 'binary(native_terminal) & test(/^clipboard_replacement::native_clipboard_replacement_/)'
//!  -j 2 --no-tests fail`
use super::desktop_fixture::{bounded_output, Desktop};
use super::*;
use std::io::{BufRead, BufReader, Write};
use std::process::{ChildStdin, ExitStatus};
use std::sync::mpsc;
use yinz_client::update::resume::{AttemptTicket, BoundRecord, Direction};
use yinz_native_terminal::clipboard_fixture::{
    self as fx, ClipboardTarget, LeaseState, LeaseStatus, PublisherLease,
};
use yinz_types::{
    data::ClientId,
    session_update::ServerIdentity,
    update_client::{NativeClaim, RESUME_ARG},
};

const WAIT: Duration = Duration::from_secs(20);
const CLIENT: u32 = 9;
const PLAN_ENV: &str = "YINZ_TEST_CLIPBOARD_LEASE_PLAN";
/// Ample grace: only the expiry assertions depend on the deadline, and a relaunch chain
/// (forward, death, rollback) must never race it.
const AMPLE_GRACE_MS: u64 = 120_000;

fn yinz() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_yinz"))
}

fn fixture_binary() -> PathBuf {
    let example =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/examples/clipboard_lease_fixture");
    assert!(
        example.is_file(),
        "build the fixture with cargo build --features native-terminal --example \
         clipboard_lease_fixture, or use cargo x test -p yinz"
    );
    example
}

fn grant(generation: u32) -> NativeClaim {
    NativeClaim {
        attempt: uuid::Uuid::from_u128(0x333_0000 + u128::from(generation)),
        generation,
        destination: ServerIdentity {
            server_pid: 4242,
            server_instance: "clipboard-replacement".into(),
        },
    }
}

/// A fixture process driven line by line over its stdin and stdout, across its exec.
struct Proc {
    child: Option<Child>,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
}

impl Proc {
    fn spawn(command: &mut Command) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child: Some(child),
            stdin,
            lines,
        }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// The next line, which must start with `prefix`; returns the rest.
    fn expect(&mut self, prefix: &str) -> String {
        let line = self
            .lines
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| panic!("timed out waiting for {prefix:?}"));
        assert!(
            line.starts_with(prefix),
            "expected {prefix:?}, got {line:?}"
        );
        line[prefix.len()..].trim().to_owned()
    }

    fn command(&mut self, line: &str, prefix: &str) -> String {
        self.send(line);
        self.expect(prefix)
    }

    /// SIGKILL and reap.
    fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn wait(&mut self) -> ExitStatus {
        let child = self.child.as_mut().unwrap();
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                self.child = None;
                return status;
            }
            assert!(Instant::now() < deadline, "the fixture did not exit");
            std::thread::park_timeout(Duration::from_millis(10));
        }
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        self.kill();
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Backend {
    Wayland,
    X11,
}

/// One private desktop, its record root, distinct forward and rollback images and the plan
/// every fixture process reads.
struct Case {
    desktop: Desktop,
    backend: Backend,
    root: tempfile::TempDir,
    images: tempfile::TempDir,
    plan: serde_json::Value,
    plan_path: PathBuf,
    operation: uuid::Uuid,
}

impl Case {
    fn new(label: &str, backend: Backend) -> Self {
        let mut desktop = Desktop::sway(label);
        let desk = match backend {
            Backend::Wayland => serde_json::json!({"wayland": {
                "runtime": desktop.runtime, "socket": desktop.socket_name,
            }}),
            Backend::X11 => serde_json::json!({"x11": {"display": desktop.start_xwayland()}}),
        };
        let root = tempfile::tempdir().unwrap();
        let images = tempfile::tempdir().unwrap();
        let image = |direction: &str| {
            let directory = images.path().join(direction);
            fs::create_dir(&directory).unwrap();
            let path = directory.join("clipboard_lease_fixture");
            yinz_test_support::copy_executable(&fixture_binary(), &path);
            path
        };
        let (forward, rollback) = (image("forward"), image("rollback"));
        let operation = uuid::Uuid::new_v4();
        let plan = serde_json::json!({
            "root": root.path(),
            "operation": operation,
            "source_client": CLIENT,
            "publisher": yinz(),
            "forward": forward,
            "rollback": rollback,
            "grace_ms": AMPLE_GRACE_MS,
            "desktop": desk,
        });
        let plan_path = images.path().join("plan.json");
        let mut case = Self {
            desktop,
            backend,
            root,
            images,
            plan,
            plan_path,
            operation,
        };
        case.write_plan();
        case
    }

    fn set(&mut self, key: &str, value: serde_json::Value) {
        self.plan[key] = value;
        self.write_plan();
    }

    fn write_plan(&mut self) {
        fs::write(&self.plan_path, serde_json::to_vec(&self.plan).unwrap()).unwrap();
    }

    fn image(&self, direction: Direction) -> PathBuf {
        let key = match direction {
            Direction::Forward => "forward",
            Direction::Rollback => "rollback",
        };
        PathBuf::from(self.plan[key].as_str().unwrap())
    }

    fn command(&self, program: &Path) -> Command {
        let home = self.images.path().join("home");
        fs::create_dir_all(&home).unwrap();
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &self.desktop.runtime)
            .env(PLAN_ENV, &self.plan_path);
        command
    }

    /// The source window, with its first copy published and settled.
    fn source(&self, text: &str) -> Proc {
        let mut source = Proc::spawn(self.command(&fixture_binary()).arg("source"));
        source.expect("ready");
        assert_eq!(
            source.command(&format!("copy regular {text}"), "copied"),
            "held=false"
        );
        assert_eq!(source.command("settle", "settled"), "regular");
        source
    }

    /// The source window, with distinct CLIPBOARD and PRIMARY copies published and settled.
    fn source_both(&self, regular: &str, primary: &str) -> Proc {
        let mut source = self.source(regular);
        assert_eq!(
            source.command(&format!("copy primary {primary}"), "copied"),
            "held=false"
        );
        assert_eq!(source.command("settle", "settled"), "regular,primary");
        source
    }

    fn pid(source: &mut Proc) -> u32 {
        source.command("pid", "pid").parse().unwrap()
    }

    fn prepare(source: &mut Proc) -> (PathBuf, PublisherLease) {
        let prepared = source.command("prepare", "prepared");
        let (path, lease) = prepared.split_once('\t').unwrap();
        (PathBuf::from(path), serde_json::from_str(lease).unwrap())
    }

    /// The coordinator authorizes the next attempt on the record.
    fn authorize(&self, record: &Path, direction: Direction, generation: u32) -> AttemptTicket {
        BoundRecord::adopt(record, self.operation, ClientId::new(CLIENT))
            .unwrap()
            .authorize(direction, &grant(generation))
            .unwrap()
    }

    /// Exec the source into `ticket`'s pinned image; the same process continues as it.
    fn exec(source: &mut Proc, ticket: &AttemptTicket) {
        source.send(&format!("exec {}", serde_json::to_string(ticket).unwrap()));
    }

    /// A recovery launcher starts `ticket`'s image as a new process.
    fn launch(&self, record: &Path, ticket: &AttemptTicket) -> Proc {
        Proc::spawn(
            self.command(&self.image(ticket.direction))
                .arg(RESUME_ARG)
                .arg(record)
                .args(ticket.entry_args()),
        )
    }

    fn paste(&self) -> Option<String> {
        self.read(ClipboardTarget::Regular)
    }

    /// `target` as an independent client reads it.
    fn read(&self, target: ClipboardTarget) -> Option<String> {
        match self.backend {
            Backend::Wayland => self.desktop.paste(target == ClipboardTarget::Primary),
            Backend::X11 => {
                fx::x11_read(self.display(), target, Duration::from_secs(10))
                    .unwrap()
                    .text
            },
        }
    }

    fn display(&self) -> &str {
        self.desktop.display.as_deref().unwrap()
    }

    /// Wait until the regular selection reads `expected`.
    fn wait_paste(&self, expected: Option<&str>) {
        let deadline = Instant::now() + WAIT;
        loop {
            let pasted = self.paste();
            if pasted.as_deref() == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the selection reads {pasted:?}, not {expected:?}"
            );
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }

    /// Wait until CLIPBOARD and PRIMARY read `regular` and `primary`, each independently.
    fn wait_reads(&self, regular: Option<&str>, primary: Option<&str>) {
        let deadline = Instant::now() + WAIT;
        loop {
            let read = (
                self.read(ClipboardTarget::Regular),
                self.read(ClipboardTarget::Primary),
            );
            if (read.0.as_deref(), read.1.as_deref()) == (regular, primary) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "CLIPBOARD and PRIMARY read {read:?}, not {:?}",
                (regular, primary)
            );
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }

    /// Both targets' X11 owner windows.
    fn x11_owners(&self) -> (u32, u32) {
        (
            fx::x11_owner(self.display(), ClipboardTarget::Regular).unwrap(),
            fx::x11_owner(self.display(), ClipboardTarget::Primary).unwrap(),
        )
    }
}

/// Drive a replacement from `admitted` through `closed`; returns the activated publisher pid.
fn activate(image: &mut Proc) -> u32 {
    image.expect("admitted");
    let provisional = image.command("go", "provisional pid=");
    image.command("go", "consumed");
    let active: u32 = image.command("go", "active pid=").parse().unwrap();
    assert_eq!(provisional.parse::<u32>().unwrap(), active);
    assert_eq!(image.command("go", "closed"), "retired=true");
    active
}

/// Prepare, release and exec forward: the source process continues as the forward image.
fn hand_forward(case: &Case, source: &mut Proc) -> (PathBuf, PublisherLease, AttemptTicket) {
    let (record, lease) = Case::prepare(source);
    let ticket = case.authorize(&record, Direction::Forward, 1);
    assert_eq!(source.command("release", "released"), "");
    Case::exec(source, &ticket);
    (record, lease, ticket)
}

/// Wait until process `pid` has exited. Its parent may be gone, so a zombie awaiting another
/// reaper counts as exited.
fn wait_gone(pid: u32, what: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let state = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next());
        if matches!(state, None | Some("Z")) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

fn status(lease: &PublisherLease) -> LeaseStatus {
    fx::lease_status(lease).unwrap()
}

/// Counts Wayland selection changes (CLIPBOARD or PRIMARY) as an independent client sees them.
struct SelectionEvents {
    _child: GuardedChild,
    lines: mpsc::Receiver<String>,
    seen: usize,
}

impl SelectionEvents {
    fn watch(desktop: &Desktop) -> Self {
        Self::watch_target(desktop, false)
    }

    fn watch_target(desktop: &Desktop, primary: bool) -> Self {
        let mut command = desktop.wayland_client("wl-paste");
        if primary {
            command.arg("-p");
        }
        command
            .args(["-n", "-t", "text/plain;charset=utf-8", "--watch"])
            .args(["sh", "-c", "cat; echo"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = GuardedChild::spawn(&mut command);
        let stdout = child.child().stdout.take().unwrap();
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            _child: child,
            lines,
            seen: 0,
        }
    }

    /// Wait for the event carrying `text`.
    fn expect(&mut self, text: &str) {
        let deadline = Instant::now() + WAIT;
        loop {
            let line = self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("no selection event carried {text:?}"));
            self.seen += 1;
            if line == text {
                return;
            }
        }
    }

    /// No further selection event within `quiet`.
    fn assert_quiet(&mut self, quiet: Duration) {
        if let Ok(line) = self.lines.recv_timeout(quiet) {
            panic!("an unexpected selection event carried {line:?}");
        }
    }
}

// (a) Forward replacement keeps the very publisher serving both CLIPBOARD and PRIMARY, its
// X11 owner windows, and causes no Wayland selection event on either target.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_forward_wayland() {
    const REGULAR: &str = "across the replacement";
    const PRIMARY: &str = "primary across the replacement";
    let case = Case::new("forward-wayland", Backend::Wayland);
    let mut source = case.source_both(REGULAR, PRIMARY);
    let pid = Case::pid(&mut source);
    let mut events = SelectionEvents::watch(&case.desktop);
    let mut primary_events = SelectionEvents::watch_target(&case.desktop, true);
    events.expect(REGULAR);
    primary_events.expect(PRIMARY);
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    let (_record, lease, ticket) = hand_forward(&case, &mut source);
    assert_eq!(
        source.expect("admitted"),
        format!(
            "forward {} Original observation={{\"text\":\"\"}}",
            ticket.sequence
        )
    );
    // While Released the publisher keeps serving both offers.
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    assert_eq!(status(&lease).state, LeaseState::Released);
    let provisional: u32 = source.command("go", "provisional pid=").parse().unwrap();
    assert_eq!(provisional, pid);
    assert_eq!(
        status(&lease).state,
        LeaseState::Provisional(ticket.clone())
    );
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    source.command("go", "consumed");
    assert_eq!(source.command("go", "active pid="), pid.to_string());
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    assert_eq!(source.command("go", "closed"), "retired=true");
    assert!(!lease.endpoint.parent().unwrap().exists());
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    // Nothing was set again on either target.
    events.assert_quiet(Duration::from_millis(500));
    primary_events.assert_quiet(Duration::ZERO);
    // The forward window copies both targets through the adopted publisher.
    source.command("copy regular after the replacement", "copied");
    source.command("copy primary primary after the replacement", "copied");
    assert_eq!(source.command("settle", "settled"), "regular,primary");
    events.expect("after the replacement");
    primary_events.expect("primary after the replacement");
    case.wait_reads(
        Some("after the replacement"),
        Some("primary after the replacement"),
    );
    assert_eq!(Case::pid(&mut source), pid);
    source.send("exit");
    assert!(source.wait().success());
    wait_gone(pid, "the publisher to exit after Shutdown");
    case.wait_reads(None, None);
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_forward_x11() {
    const REGULAR: &str = "x11 across the replacement";
    const PRIMARY: &str = "x11 primary across the replacement";
    let case = Case::new("forward-x11", Backend::X11);
    let mut source = case.source_both(REGULAR, PRIMARY);
    let pid = Case::pid(&mut source);
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    let owners = case.x11_owners();
    assert_ne!(owners.0, 0);
    assert_eq!(owners.0, owners.1, "one publisher window owns both targets");
    hand_forward(&case, &mut source);
    source.expect("admitted");
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    source.command("go", "provisional pid=");
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    source.command("go", "consumed");
    assert_eq!(source.command("go", "active pid="), pid.to_string());
    assert_eq!(source.command("go", "closed"), "retired=true");
    assert_eq!(
        case.x11_owners(),
        owners,
        "the same X11 owner window serves both targets across the replacement"
    );
    case.wait_reads(Some(REGULAR), Some(PRIMARY));
    source.command("copy regular x11 after", "copied");
    source.command("copy primary x11 primary after", "copied");
    assert_eq!(source.command("settle", "settled"), "regular,primary");
    case.wait_reads(Some("x11 after"), Some("x11 primary after"));
    assert_eq!(case.x11_owners(), owners);
}

// (b) The forward image dies while Provisional, after Consume, or after Activate; a rollback
// claimant for the coordinator's next attempt adopts the same publisher.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_rollback_after_forward_death() {
    for (stage, role) in [
        ("provisional", "Original"),
        ("consumed", "Backup"),
        ("active", "Backup"),
    ] {
        let case = Case::new(&format!("rollback-{stage}"), Backend::Wayland);
        let mut forward = case.source_both("before the death", "primary before the death");
        let pid = Case::pid(&mut forward);
        let (record, lease, _) = hand_forward(&case, &mut forward);
        forward.expect("admitted");
        forward.command("go", "provisional");
        if stage != "provisional" {
            forward.command("go", "consumed");
        }
        if stage == "active" {
            forward.command("go", "active");
        }
        forward.send("die");
        assert!(!forward.wait().success(), "{stage}");
        assert!(fx::process_exists(pid), "{stage}: the publisher survives");
        let deadline = Instant::now() + WAIT;
        while status(&lease).state != LeaseState::Released {
            assert!(
                Instant::now() < deadline,
                "{stage}: the lease never returned"
            );
            std::thread::park_timeout(Duration::from_millis(20));
        }
        case.wait_reads(Some("before the death"), Some("primary before the death"));
        let ticket = case.authorize(&record, Direction::Rollback, 2);
        let mut rollback = case.launch(&record, &ticket);
        assert!(
            rollback
                .expect("admitted")
                .starts_with(&format!("rollback {} {role}", ticket.sequence)),
            "{stage}"
        );
        assert_eq!(rollback.command("go", "provisional pid="), pid.to_string());
        rollback.command("go", "consumed");
        assert_eq!(rollback.command("go", "active pid="), pid.to_string());
        rollback.command("go", "closed");
        case.wait_reads(Some("before the death"), Some("primary before the death"));
        rollback.command("copy regular after the rollback", "copied");
        rollback.command("copy primary primary after the rollback", "copied");
        assert_eq!(rollback.command("settle", "settled"), "regular,primary");
        case.wait_reads(
            Some("after the rollback"),
            Some("primary after the rollback"),
        );
    }
}

// (c) A failed exec leaves the source in charge: it reclaims its own publisher for the
// attempt it authorized.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_failed_exec() {
    let case = Case::new("failed-exec", Backend::Wayland);
    let mut source = case.source("kept by the source");
    let pid = Case::pid(&mut source);
    let (record, _lease) = Case::prepare(&mut source);
    let ticket = case.authorize(&record, Direction::Forward, 1);
    source.command("release", "released");
    // The forward image changes after it was pinned: exec is refused before it happens.
    fs::write(case.image(Direction::Forward), "#!/bin/sh\nexit 0\n").unwrap();
    Case::exec(&mut source, &ticket);
    assert_eq!(source.expect("exec-failed"), "identity-mismatch");
    case.wait_paste(Some("kept by the source"));
    assert_eq!(
        source.command(
            &format!("reclaim {}", serde_json::to_string(&ticket).unwrap()),
            "reclaimed pid="
        ),
        pid.to_string()
    );
    source.command("copy regular after reclaim", "copied");
    assert_eq!(source.command("settle", "settled"), "regular");
    case.wait_paste(Some("after reclaim"));
}

// (d) A claim for an attempt the coordinator has replaced is Stale; the current attempt
// claims.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_stale_claim() {
    let case = Case::new("stale-claim", Backend::Wayland);
    let mut forward = case.source("stale");
    let pid = Case::pid(&mut forward);
    let (record, lease, _) = hand_forward(&case, &mut forward);
    forward.expect("admitted");
    let ticket = case.authorize(&record, Direction::Rollback, 2);
    assert_eq!(forward.command("go", "claim-refused"), "stale");
    assert_eq!(forward.wait().code(), Some(3));
    assert_eq!(status(&lease).state, LeaseState::Released);
    let mut rollback = case.launch(&record, &ticket);
    assert_eq!(activate(&mut rollback), pid);
    case.wait_paste(Some("stale"));
}

// (e) A claimant on another desktop is refused; the lease stays for the right one.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_wrong_desktop() {
    let mut case = Case::new("wrong-desktop", Backend::Wayland);
    let other = Desktop::sway("wrong-desktop-other");
    case.set(
        "claimant_desktop",
        serde_json::json!({"wayland": {"runtime": other.runtime, "socket": other.socket_name}}),
    );
    let mut forward = case.source("on the right desktop");
    let pid = Case::pid(&mut forward);
    let (record, lease, _) = hand_forward(&case, &mut forward);
    forward.expect("admitted");
    assert_eq!(forward.command("go", "claim-refused"), "desktop_mismatch");
    forward.wait();
    assert_eq!(status(&lease).state, LeaseState::Released);
    assert_eq!(other.paste(false), None);
    case.set("claimant_desktop", serde_json::Value::Null);
    let ticket = case.authorize(&record, Direction::Rollback, 2);
    let mut rollback = case.launch(&record, &ticket);
    assert_eq!(activate(&mut rollback), pid);
    case.wait_paste(Some("on the right desktop"));
}

// (f) A copy made during preparation is held: release is refused with NewerWrite, and cancel
// delivers it, so the next paste reads it.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_cancel_before_release() {
    let case = Case::new("cancel", Backend::Wayland);
    let mut source = case.source("before preparation");
    let (_record, lease) = Case::prepare(&mut source);
    assert_eq!(
        source.command("copy regular during preparation", "copied"),
        "held=true"
    );
    case.wait_paste(Some("before preparation"));
    assert_eq!(source.command("release", "refused"), "newer_write");
    assert_eq!(status(&lease).state, LeaseState::Prepared);
    source.command("cancel", "cancelled");
    assert!(!lease.endpoint.parent().unwrap().exists());
    assert_eq!(source.command("settle", "settled"), "regular");
    case.wait_paste(Some("during preparation"));
}

// (g) A source that lost ReleaseForExec's reply resolves it through the endpoint; one that
// dies before sending it aborts the lease, and the publisher releases and exits.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_lost_release_reply() {
    let case = Case::new("lost-reply", Backend::Wayland);
    let mut source = case.source("released once");
    let (record, lease) = Case::prepare(&mut source);
    let ticket = case.authorize(&record, Direction::Forward, 1);
    source.command("release", "released");
    let resolved: LeaseStatus = serde_json::from_str(&source.command("status", "status")).unwrap();
    assert_eq!(resolved.state, LeaseState::Released);
    assert!(resolved.remaining_ms.unwrap() > AMPLE_GRACE_MS / 2);
    // Released means exec, never cancel.
    Case::exec(&mut source, &ticket);
    activate(&mut source);
    assert!(!lease.endpoint.parent().unwrap().exists());

    let case = Case::new("eof-before-release", Backend::Wayland);
    let mut source = case.source("aborted");
    let pid = Case::pid(&mut source);
    let (_record, lease) = Case::prepare(&mut source);
    source.send("die");
    source.wait();
    wait_gone(pid, "the aborted publisher to exit");
    assert!(!lease.endpoint.parent().unwrap().exists());
    case.wait_paste(None);
}

// (h) No claimant before the deadline: the orphan retires without clearing the competitor
// that took the selection meanwhile.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_expiry_and_competitor() {
    for backend in [Backend::Wayland, Backend::X11] {
        let mut case = Case::new("expiry", backend);
        // The one short grace: this case asserts the expiry itself.
        case.set("grace_ms", 1500.into());
        let mut source = case.source("orphaned");
        let pid = Case::pid(&mut source);
        let (record, lease) = Case::prepare(&mut source);
        case.authorize(&record, Direction::Forward, 1);
        source.command("release", "released");
        let (_wayland, x11) = match backend {
            Backend::Wayland => (Some(case.desktop.competing_copy(false, "competitor")), None),
            Backend::X11 => (
                None,
                Some(fx::x11_hold(case.display(), ClipboardTarget::Regular).unwrap()),
            ),
        };
        if backend == Backend::Wayland {
            case.wait_paste(Some("competitor"));
        }
        wait_gone(pid, "the orphan to retire");
        assert!(!lease.endpoint.parent().unwrap().exists());
        match (backend, x11) {
            (Backend::X11, Some(owner)) => assert_eq!(
                fx::x11_owner(case.display(), ClipboardTarget::Regular).unwrap(),
                owner.window(),
                "the competitor still owns the selection"
            ),
            _ => case.wait_paste(Some("competitor")),
        }
        source.send("exit");
    }
}

// (i) Pastes keep working at every step of a Wayland replacement.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_wayland_surviving_paste() {
    let case = Case::new("surviving-paste", Backend::Wayland);
    let mut source = case.source(&"survives ".repeat(100_000));
    let expected = "survives ".repeat(100_000);
    let (_record, _lease, _) = hand_forward(&case, &mut source);
    // A large paste started while Released completes while the claim proceeds.
    let mut command = case.desktop.wayland_client("wl-paste");
    command.args(["-n", "-t", "text/plain;charset=utf-8"]);
    let paste = std::thread::spawn(move || bounded_output(&mut command, WAIT));
    source.expect("admitted");
    source.command("go", "provisional");
    case.wait_paste(Some(&expected));
    source.command("go", "consumed");
    source.command("go", "active");
    case.wait_paste(Some(&expected));
    source.command("go", "closed");
    let output = paste.join().unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}

// (j) A desktop observation too large for the record is recorded as Indeterminate; the
// lease still transfers.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_oversized_observation() {
    let mut case = Case::new("oversized", Backend::Wayland);
    // A 3 MiB observation; escaping doubles each newline past the record limit.
    case.set("observation", "\n".repeat(3 << 20).into());
    let mut source = case.source("observed");
    let pid = Case::pid(&mut source);
    hand_forward(&case, &mut source);
    let admitted = source.expect("admitted");
    assert!(
        admitted.ends_with("observation=\"indeterminate\""),
        "{admitted}"
    );
    source.command("go", "provisional");
    source.command("go", "consumed");
    assert_eq!(source.command("go", "active pid="), pid.to_string());
}

// (k) An image without the lease refuses the probe: the source cancels and keeps copying.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_incompatible_publisher() {
    let case = Case::new("incompatible", Backend::Wayland);
    let rollback = case.image(Direction::Rollback);
    fs::remove_file(&rollback).unwrap();
    yinz_test_support::write_warm_script(
        &rollback,
        "echo \"error: unexpected argument '$1' found\" >&2\nexit 2",
    );
    let mut source = case.source("compatible only");
    let refused = source.command("prepare", "unsupported");
    assert_eq!(refused, "unsupported-publisher cancelled=true");
    assert_eq!(fs::read_dir(case.root.path()).unwrap().count(), 0);
    source.command("copy regular after the refusal", "copied");
    assert_eq!(source.command("settle", "settled"), "regular");
    case.wait_paste(Some("after the refusal"));
}

// A copy made while the replacement's claim is provisional is held by its window: no second
// owner starts, and the copy reaches the adopted publisher after Activate.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_provisional_copy() {
    let case = Case::new("provisional-copy", Backend::Wayland);
    let mut source = case.source("before the claim");
    let pid = Case::pid(&mut source);
    let mut events = SelectionEvents::watch(&case.desktop);
    events.expect("before the claim");
    hand_forward(&case, &mut source);
    source.expect("admitted");
    source.command("go", "provisional");
    assert_eq!(
        source.command("copy regular during the claim", "copied"),
        "holding=true"
    );
    events.assert_quiet(Duration::from_millis(500));
    case.wait_paste(Some("before the claim"));
    source.command("go", "consumed");
    assert_eq!(source.command("go", "active pid="), pid.to_string());
    events.expect("during the claim");
    case.wait_paste(Some("during the claim"));
    source.command("go", "closed");
    assert_eq!(Case::pid(&mut source), pid);
}

// (a) on a real attached window: the production App, attached to a session as a window
// carrying the lease, adopts the same publisher for CLIPBOARD and PRIMARY. While its claim is
// provisional its pastes send nothing; after Activate its pastes read both targets through
// the adopted publisher, and a pane's OSC 52 reads get no clipboard contents.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_attached_window_wayland() {
    let desktop = Desktop::sway("attached-window-wayland");
    drive_adopting_window(&format!(
        "wayland {} {}",
        desktop.runtime.display(),
        desktop.socket_name
    ));
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_attached_window_x11() {
    let mut desktop = Desktop::sway("attached-window-x11");
    let display = desktop.start_xwayland();
    drive_adopting_window(&format!("x11 {display}"));
}

const ADOPTING_DRIVER: &str = "YINZ_CLIPBOARD_ADOPTING_DRIVER";
const ADOPTING_BINDING: &str = "YINZ_CLIPBOARD_ADOPTING_BINDING";
const WINDOW_SESSION: &str = "lease-window";
/// A paste of this text makes the pane ask for both selections over OSC 52.
const OSC52_PROBE: &str = "osc52-probe";

/// Start a session whose pane records its input, then run the adopting window driver inside
/// the session's socket namespace.
fn drive_adopting_window(binding: &str) {
    let fixture = NativeFixture::new();
    let root = fixture.fixture.path();
    fs::write(
        &fixture.config,
        // Middle click pastes PRIMARY when copies go there. Paste-buffer reads are forwarded to
        // the window, so the window itself must answer them without contents.
        "detachable_panes false\nload_plugins clear-defaults=true\npane_frames false\n\
         copy_clipboard \"primary\"\ndangerously_enable_paste_buffer_read true\n\
         terminal { clipboard_publisher true; system_fonts false; }\n",
    )
    .unwrap();
    let script = root.join("record.py");
    fs::write(
        &script,
        format!(
            "import os, sys, tty\ntty.setraw(0)\nout = open(sys.argv[1], 'ab', buffering=0)\n\
             sys.stdout.write('lease-window-ready\\r\\n'); sys.stdout.flush()\n\
             seen = b''\nprobed = False\n\
             while True:\n    c = os.read(0, 65536)\n    if not c: break\n    out.write(c)\n\
             \x20   seen += c\n\
             \x20   if not probed and b'{OSC52_PROBE}' in seen:\n\
             \x20       probed = True\n\
             \x20       os.write(1, b'\\x1b]52;c;?\\x07\\x1b]52;p;?\\x07')\n"
        ),
    )
    .unwrap();
    fs::write(
        &fixture.layout,
        format!(
            "layout {{ pane command={:?} {{ args \"{}\" \"{}\"; }}; }}",
            yinz_test_support::python_executable(),
            script.display(),
            root.join("received").display()
        ),
    )
    .unwrap();
    let capture = root.join("create.frames");
    fixture.capture_until(
        WINDOW_SESSION,
        &mut fixture.headless_terminal(WINDOW_SESSION, true, &capture),
        &capture,
        "pane ready",
        |recording| recording.grid_and_marker("lease-window-ready").is_some(),
    );
    let mut driver = Command::new(std::env::current_exe().unwrap());
    fixture.fixture.inherit(&mut driver);
    driver
        .args([
            "--exact",
            "clipboard_replacement::clipboard_fixture_helper_adopting_window",
            "--ignored",
            "--nocapture",
        ])
        .env(ADOPTING_DRIVER, root)
        .env(ADOPTING_BINDING, binding)
        .env("YINZ_SOCKET_DIR", fixture.fixture.socket_dir())
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("YINZ_TEST_CACHE_DIR", &fixture.cache)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = GuardedChild::spawn(&mut driver).wait_with_output().unwrap();
    let ran = String::from_utf8_lossy(&output.stdout).contains("1 passed");
    assert_success(output);
    assert!(ran, "the adopting window driver must run");
}

/// Runs inside the fixture's socket namespace, started by `drive_adopting_window`. The source
/// controller and the adopting window share this process; the publisher is the source's.
#[test]
#[ignore = "driven under the real fixture's socket namespace"]
fn clipboard_fixture_helper_adopting_window() {
    use super::clipboard_publisher::{wl_paste, x11_text};
    use std::os::unix::fs::DirBuilderExt;
    use yinz_client::update::resume::{ExecutableIdentity, Executables};
    use yinz_native_terminal::clipboard_fixture::{FixtureBinding, FixtureHandle};
    use ClipboardTarget::{Primary, Regular};

    let root = PathBuf::from(std::env::var_os(ADOPTING_DRIVER).unwrap());
    let spec = std::env::var(ADOPTING_BINDING).unwrap();
    let parts: Vec<String> = spec.split(' ').map(str::to_owned).collect();
    let binding = match parts.as_slice() {
        [kind, display] if kind == "x11" => FixtureBinding::x11(display).unwrap(),
        [kind, runtime, name] if kind == "wayland" => {
            FixtureBinding::wayland(Path::new(runtime), name).unwrap()
        },
        other => panic!("unknown driver binding {other:?}"),
    };
    let read = |target: ClipboardTarget| match parts.as_slice() {
        [_, display] => x11_text(display, target),
        [_, runtime, name] => wl_paste(Path::new(runtime), name, target == Primary),
        _ => unreachable!(),
    };
    let wait_reads = |regular: &str, primary: &str| {
        let deadline = Instant::now() + WAIT;
        loop {
            let seen = (read(Regular), read(Primary));
            if (seen.0.as_deref(), seen.1.as_deref()) == (Some(regular), Some(primary)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "CLIPBOARD and PRIMARY read {seen:?}, not {:?}",
                (regular, primary)
            );
            std::thread::park_timeout(Duration::from_millis(50));
        }
    };
    let owners = || {
        let [_, display] = parts.as_slice() else {
            return None;
        };
        Some((
            fx::x11_owner(display, Regular).unwrap(),
            fx::x11_owner(display, Primary).unwrap(),
        ))
    };

    // The source window's controller publishes both targets, then hands the publisher over.
    let source = FixtureHandle::new(yinz(), &binding).unwrap();
    source.copy(Regular, "regular before ✓");
    source.copy(Primary, "primary before ✓");
    assert_eq!(source.settle(WAIT).unwrap(), vec![Regular, Primary]);
    let pid = source.pid().unwrap();
    wait_reads("regular before ✓", "primary before ✓");
    let owners_before = owners();
    let lease_root = root.join("lease");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&lease_root)
        .unwrap();
    let operation = uuid::Uuid::new_v4();
    let lease = source
        .prepare(
            operation,
            Duration::from_millis(AMPLE_GRACE_MS),
            &lease_root,
        )
        .unwrap();
    let image = ExecutableIdentity::of_path(yinz()).unwrap();
    let record = fx::write_leased_record(
        &lease_root,
        operation,
        CLIENT,
        &lease,
        "",
        Executables {
            forward: image,
            rollback: image,
        },
    )
    .unwrap();
    let ticket = BoundRecord::adopt(&record.path(), operation, ClientId::new(CLIENT))
        .unwrap()
        .authorize(Direction::Forward, &grant(1))
        .unwrap();
    if let Err((_, error)) = source.release(&record.path(), CLIENT) {
        panic!("release: {error:#}");
    }
    assert_eq!(status(&lease).state, LeaseState::Released);
    wait_reads("regular before ✓", "primary before ✓");

    // The replacement window attaches carrying the lease and claims it from its own binding.
    let opts = yinz_cli::args::CliArgs {
        config: Some(root.join("config.kdl")),
        config_dir: Some(root.join("config-dir")),
        data_dir: Some(root.join("data")),
        ..Default::default()
    };
    let mut live =
        fx::LiveClipboard::open_awaiting_adoption(opts, WINDOW_SESSION, &binding, yinz()).unwrap();
    live.wait_for("lease-window-ready", WAIT).unwrap();
    assert!(live.holding());
    let desktop = live.desktop().expect("the window's desktop identity");
    let claim = fx::claim_lease(&lease, &ticket, &desktop).unwrap();
    assert_eq!(claim.pid(), pid);
    assert_eq!(claim.owned(), vec![Regular, Primary]);
    assert_eq!(
        status(&lease).state,
        LeaseState::Provisional(ticket.clone())
    );
    // While provisional, pastes read nothing and start no read; the publisher keeps serving.
    live.paste_shortcut().unwrap();
    live.middle_click().unwrap();
    assert!(!live.paste_busy());
    assert_eq!(live.publisher_pid(), None);
    wait_reads("regular before ✓", "primary before ✓");

    live.adopt(claim, &binding).unwrap();
    assert!(!live.holding());
    assert_eq!(live.publisher_pid(), Some(pid));
    live.close_recovery().unwrap();
    assert!(!lease.endpoint.parent().unwrap().exists());
    // The same publisher serves both offers: nothing was set again.
    wait_reads("regular before ✓", "primary before ✓");
    assert_eq!(owners(), owners_before);

    // The window's own pastes read each target through the adopted publisher. The pane has
    // received nothing before them, so the provisional pastes sent nothing.
    let received = root.join("received");
    let mut expected = Vec::new();
    let mut expect = |live: &mut fx::LiveClipboard, what: &str, bytes: &[u8]| {
        expected.extend_from_slice(bytes);
        if let Err(error) = live.pump_until(what, WAIT, |_| {
            fs::read(&received).unwrap_or_default().len() >= expected.len()
        }) {
            panic!(
                "{error:#}; the pane received {:?}",
                String::from_utf8_lossy(&fs::read(&received).unwrap_or_default())
            );
        }
        assert_eq!(
            String::from_utf8_lossy(&fs::read(&received).unwrap()),
            String::from_utf8_lossy(&expected),
            "{what}: exact bytes"
        );
    };
    live.paste_shortcut().unwrap();
    expect(
        &mut live,
        "Ctrl+Shift+V reads CLIPBOARD",
        "regular before ✓".as_bytes(),
    );
    live.middle_click().unwrap();
    expect(
        &mut live,
        "middle click reads PRIMARY",
        "primary before ✓".as_bytes(),
    );

    // A pane's OSC 52 reads, forwarded to this adopted window, carry no clipboard contents.
    // The window answers each at once: the server's own fallback waits 35 seconds.
    live.copy(Regular, OSC52_PROBE);
    live.paste_shortcut().unwrap();
    expect(
        &mut live,
        "the empty OSC 52 replies",
        format!("{OSC52_PROBE}\x1b]52;c;\x07\x1b]52;p;\x07").as_bytes(),
    );

    // New copies to both targets go to the same publisher.
    live.copy(Regular, "regular after ✓");
    live.copy(Primary, "primary after ✓");
    wait_reads("regular after ✓", "primary after ✓");
    assert_eq!(live.publisher_pid(), Some(pid));
    assert_eq!(owners(), owners_before);
    drop(record);
}
