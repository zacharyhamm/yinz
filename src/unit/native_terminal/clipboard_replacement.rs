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
        match self.backend {
            Backend::Wayland => self.desktop.paste(false),
            Backend::X11 => {
                fx::x11_read(
                    self.display(),
                    ClipboardTarget::Regular,
                    Duration::from_secs(10),
                )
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

/// Counts Wayland regular-selection changes as an independent client sees them.
struct SelectionEvents {
    _child: GuardedChild,
    lines: mpsc::Receiver<String>,
    seen: usize,
}

impl SelectionEvents {
    fn watch(desktop: &Desktop) -> Self {
        let mut command = desktop.wayland_client("wl-paste");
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

// (a) Forward replacement keeps the very publisher, its X11 owner window, and causes no
// Wayland selection event.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_forward_wayland() {
    let case = Case::new("forward-wayland", Backend::Wayland);
    let mut source = case.source("across the replacement");
    let pid = Case::pid(&mut source);
    let mut events = SelectionEvents::watch(&case.desktop);
    events.expect("across the replacement");
    let (_record, lease, ticket) = hand_forward(&case, &mut source);
    assert_eq!(
        source.expect("admitted"),
        format!(
            "forward {} Original observation={{\"text\":\"\"}}",
            ticket.sequence
        )
    );
    // While Released the publisher keeps serving the offer.
    case.wait_paste(Some("across the replacement"));
    assert_eq!(status(&lease).state, LeaseState::Released);
    let provisional: u32 = source.command("go", "provisional pid=").parse().unwrap();
    assert_eq!(provisional, pid);
    assert_eq!(
        status(&lease).state,
        LeaseState::Provisional(ticket.clone())
    );
    case.wait_paste(Some("across the replacement"));
    source.command("go", "consumed");
    assert_eq!(source.command("go", "active pid="), pid.to_string());
    assert_eq!(source.command("go", "closed"), "retired=true");
    assert!(!lease.endpoint.parent().unwrap().exists());
    case.wait_paste(Some("across the replacement"));
    events.assert_quiet(Duration::from_millis(500));
    // The forward window copies through the adopted publisher.
    source.command("copy regular after the replacement", "copied");
    assert_eq!(source.command("settle", "settled"), "regular");
    events.expect("after the replacement");
    case.wait_paste(Some("after the replacement"));
    assert_eq!(Case::pid(&mut source), pid);
    source.send("exit");
    assert!(source.wait().success());
    wait_gone(pid, "the publisher to exit after Shutdown");
    case.wait_paste(None);
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_replacement_forward_x11() {
    let case = Case::new("forward-x11", Backend::X11);
    let mut source = case.source("x11 across the replacement");
    let pid = Case::pid(&mut source);
    let owner = fx::x11_owner(case.display(), ClipboardTarget::Regular).unwrap();
    assert_ne!(owner, 0);
    hand_forward(&case, &mut source);
    assert_eq!(activate(&mut source), pid);
    assert_eq!(
        fx::x11_owner(case.display(), ClipboardTarget::Regular).unwrap(),
        owner,
        "the same X11 owner window serves across the replacement"
    );
    case.wait_paste(Some("x11 across the replacement"));
    source.command("copy regular x11 after", "copied");
    assert_eq!(source.command("settle", "settled"), "regular");
    case.wait_paste(Some("x11 after"));
    assert_eq!(
        fx::x11_owner(case.display(), ClipboardTarget::Regular).unwrap(),
        owner
    );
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
        let mut forward = case.source("before the death");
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
        case.wait_paste(Some("before the death"));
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
        case.wait_paste(Some("before the death"));
        rollback.command("copy regular after the rollback", "copied");
        assert_eq!(rollback.command("settle", "settled"), "regular");
        case.wait_paste(Some("after the rollback"));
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
