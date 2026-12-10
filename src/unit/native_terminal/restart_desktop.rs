//! Real-process acceptance of the native update restart on Linux desktops, with the clipboard
//! publisher lease (#428, from #257 and #333). Each case runs on a private headless sway, and
//! L1 also on a rootful Xwayland.
//!
//! As in `native_restart.rs`, the coordinator, migration, servers, the source window's restart,
//! the `execve`, the leased entry and the successor are production code. Here the source and
//! successor are real winit windows: the `native_restart` shim in `desktop` mode runs the
//! production window, with only its exec as the seam, and the successor admits through the
//! production `admit_native_input`. The clipboard publisher is the shipped `yinz` binary,
//! started by the window's production clipboard. The source copies through the session, with
//! an OSC 52 written by a pane, and the desktop is observed as independent clients and through
//! the lease's status. Rollback and foreign claimants play other launchers through
//! `BoundRecord::adopt` and `authorize`, as `clipboard_replacement.rs` does.
//!
//! L3, L4 and L5 follow the ordering rule of `native_restart.rs`: the successor is deferred at
//! the consume gate until the first coordinator exited with the journal Complete.
//!
//! Run with (Linux, `sway`, `Xwayland` and `wl-clipboard` on PATH):
//! `cargo x test -- -p yinz --run-ignored only -j 2
//!  -E 'binary(yinz) & test(/^live_update::tests::client_update_real::restart_desktop::/)'
//!  --no-tests fail`
//!
//! `desktop_fixture.rs` is mounted here too, so the filter also selects this tree's copy of the
//! fixture's own ignored regression.
#[path = "desktop_fixture.rs"]
mod desktop_fixture;

use super::native_restart::{grant_of, shim_binary, Event, Restart};
use super::*;
use crate::live_update::journal::Phase;
use desktop_fixture::Desktop;
use yinz_client::update::resume::{BoundRecord, Direction};
use yinz_native_terminal::clipboard_fixture::{
    self as fx, FixtureBinding, LeaseState, PublisherLease,
};
use yinz_types::{session_update::ServerIdentity, update_client::NativeClaim};

/// The publisher entry argument (`yinz_native_terminal`'s `clipboard_publisher::ARG`).
const PUBLISHER_ARG: &[u8] = b"--native-clipboard-publisher";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Backend {
    Wayland,
    X11,
}

/// One update of a session whose native window runs on a private desktop.
struct Case {
    desktop: Desktop,
    backend: Backend,
    restart: Restart,
}

impl Case {
    fn start(label: &str, backend: Backend, holds: &str, failures: usize) -> Self {
        let mut desktop = Desktop::sway(label);
        let display = (backend == Backend::X11).then(|| desktop.start_xwayland());
        let runtime = desktop.runtime.clone();
        let socket = desktop.socket_name.clone();
        let restart = Restart::start_on(
            "desktop",
            yinz_types::session_update::ReleaseChannel::Prerelease,
            holds,
            failures,
            &shim_binary(),
            |fixture| {
                // The windows' own configuration (the server reads `--config`): copies go to
                // the separate publisher process, whose lease the restart carries.
                let config = fixture.root.path().join("home/.config/yinz");
                fs::create_dir_all(&config).unwrap();
                let file = config.join("config.kdl");
                let mut text = fs::read_to_string(&file).unwrap_or_default();
                text.push_str("\nterminal {\n    clipboard_publisher true\n}\n");
                fs::write(&file, text).unwrap();
            },
            move |command: &mut Command| {
                // The desktop's runtime directory; Yinz's own paths come from TMPDIR and
                // YINZ_SOCKET_DIR, which stay the fixture's.
                command
                    .env("XDG_RUNTIME_DIR", &runtime)
                    .env("LIBGL_ALWAYS_SOFTWARE", "1");
                match &display {
                    Some(display) => command
                        .env("DISPLAY", display)
                        .env("WINIT_X11_SCALE_FACTOR", "1"),
                    None => command.env("WAYLAND_DISPLAY", &socket),
                };
            },
        );
        Self {
            desktop,
            backend,
            restart,
        }
    }

    fn binding(&self) -> FixtureBinding {
        match self.backend {
            Backend::Wayland => {
                FixtureBinding::wayland(&self.desktop.runtime, &self.desktop.socket_name).unwrap()
            },
            Backend::X11 => FixtureBinding::x11(self.desktop.display.as_deref().unwrap()).unwrap(),
        }
    }

    /// Copy `text` through the session: a new pane writes it as OSC 52.
    fn copy(&self, text: &str) {
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD.encode(text);
        let script = format!("printf '\\033]52;c;{encoded}\\007'; exec sleep 600");
        let output = self
            .restart
            .fixture
            .command()
            .args(["--session", SESSION, "run", "--", "sh", "-c", &script])
            .output()
            .unwrap();
        assert!(output.status.success(), "open the copying pane: {output:?}");
    }

    fn paste(&self) -> Option<String> {
        match self.backend {
            Backend::Wayland => self.desktop.paste(false),
            Backend::X11 => {
                fx::x11_read(
                    self.desktop.display.as_deref().unwrap(),
                    fx::ClipboardTarget::Regular,
                    Duration::from_secs(10),
                )
                .unwrap()
                .text
            },
        }
    }

    /// Wait until the regular selection reads `expected`.
    fn wait_paste(&self, expected: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let pasted = self.paste();
            if pasted.as_deref() == Some(expected) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the selection reads {pasted:?}, not {expected:?}"
            );
            std::thread::park_timeout(Duration::from_millis(50));
        }
    }

    /// Copy `text` and wait for the desktop to serve it; returns the publisher's pid.
    fn copy_published(&self, text: &str) -> u32 {
        self.copy(text);
        self.wait_paste(text);
        publisher(self.restart.source.pid())
    }

    /// Another launcher's claim on the record: `direction` with a newer generation from
    /// another destination.
    fn claimant(
        &self,
        record: &Path,
        direction: Direction,
    ) -> yinz_client::update::resume::AttemptTicket {
        BoundRecord::adopt(
            record,
            uuid::Uuid::parse_str(&self.restart.operation).unwrap(),
            self.restart.native,
        )
        .unwrap()
        .authorize(
            direction,
            &NativeClaim {
                attempt: uuid::Uuid::new_v4(),
                generation: 2,
                destination: ServerIdentity {
                    server_pid: 4242,
                    server_instance: "another-destination".into(),
                },
            },
        )
        .unwrap()
    }

    /// Claim and activate the released lease as `ticket`'s launcher; returns the publisher pid
    /// the claimant adopted.
    fn adopt(
        &self,
        lease: &PublisherLease,
        ticket: &yinz_client::update::resume::AttemptTicket,
    ) -> u32 {
        let binding = self.binding();
        let claim = fx::claim_lease(lease, ticket, &binding.desktop().unwrap()).unwrap();
        let pid = claim.pid();
        let handle = claim.activate(&binding).unwrap();
        assert_eq!(handle.pid(), Some(pid));
        // The claimant keeps serving the held selection.
        drop(handle);
        pid
    }
}

/// The lease the launch line read from the bound record.
fn lease(launch: &Event) -> PublisherLease {
    serde_json::from_value(launch.value["lease"].clone())
        .unwrap_or_else(|error| panic!("the record carries a lease: {error}: {launch:?}"))
}

/// The window's clipboard publisher: its child running the publisher entry.
fn publisher(window: u32) -> u32 {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let found = fs::read_dir("/proc").unwrap().find_map(|entry| {
            let pid: u32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let parent: u32 = stat
                .rsplit_once(')')?
                .1
                .split_whitespace()
                .nth(1)?
                .parse()
                .ok()?;
            let cmdline = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
            (parent == window
                && cmdline
                    .split(|byte| *byte == 0)
                    .any(|arg| arg == PUBLISHER_ARG))
            .then_some(pid)
        });
        if let Some(pid) = found {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "window {window} started no publisher; publishers: {:?}",
            publishers()
        );
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

/// Every running publisher, with its parent and argv, for diagnostics.
fn publishers() -> Vec<(u32, String, String)> {
    fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| {
            let pid: u32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let cmdline = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
            let text = String::from_utf8_lossy(&cmdline).replace('\0', " ");
            let parent = stat.rsplit_once(')')?.1.to_owned();
            text.contains("clipboard-publisher")
                .then_some((pid, parent, text))
        })
        .collect()
}

fn wait_released(lease: &PublisherLease, what: &str) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let status = fx::lease_status(lease);
        if matches!(&status, Ok(status) if status.state == LeaseState::Released) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: the lease reads {status:?}"
        );
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

/// L1: the forward replacement keeps the same publisher, which serves the copied text
/// throughout and the successor's copies afterwards.
fn forward_replacement(backend: Backend) {
    let case = Case::start(&format!("l1-{backend:?}"), backend, "", 0);
    let source = case.restart.source.pid();
    let before = case.copy_published("before the restart");
    case.restart.coordinate(None, false);
    let launch = case.restart.source.event("launch");
    assert_eq!(launch.value["failed"], false);
    let lease = lease(&launch);
    case.restart.source.event("promoted");
    case.restart.source.event("consumed");
    case.restart.source.event("retired");
    let journal = case.restart.journal();
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert_eq!(case.restart.source.pid(), source, "a real execve");
    assert!(fx::process_exists(before), "the publisher survives");
    assert_eq!(
        publisher(source),
        before,
        "the successor adopted the same publisher"
    );
    case.wait_paste("before the restart");
    assert_eq!(case.copy_published("after the restart"), before);
    let status = fx::lease_status(&lease);
    assert!(
        !matches!(
            &status,
            Ok(status) if matches!(status.state, LeaseState::Released | LeaseState::Prepared)
        ),
        "the successor claimed the lease: {status:?}"
    );
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_forward_keeps_the_publisher_wayland() {
    forward_replacement(Backend::Wayland);
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_forward_keeps_the_publisher_x11() {
    forward_replacement(Backend::X11);
}

/// L2: an injected exec failure reclaims the released lease with the window's own attempt:
/// the same publisher keeps serving the copy from before the restart, and the window's copies
/// after the reclaim publish through it, in order.
///
/// No copy is held across the failed exec, because production allows none (see "Real-process
/// acceptance" in docs/native-terminal.md). The panes are already on the replacement when
/// the restart starts, so no session copy reaches this window while its lease is prepared. A
/// copy the window held itself would refuse the release (`newer_write`) and the exec would
/// never run. After the release, the exec and the reclaim run in one window-thread turn.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_failed_exec_reclaims_the_lease() {
    let case = Case::start("l2", Backend::Wayland, "", 1);
    let before = case.copy_published("before the failure");
    case.restart.coordinate(None, true);
    let launch = case.restart.source.event("launch");
    assert_eq!(launch.value["failed"], true);
    let lease = lease(&launch);
    let journal = case.restart.journal();
    assert_eq!(journal.phase, Phase::RecoveryRequired, "{journal:?}");
    assert!(fx::process_exists(before));
    case.wait_paste("before the failure");
    for text in ["first after the reclaim", "second after the reclaim"] {
        assert_eq!(case.copy_published(text), before, "{text}");
    }
    let status = fx::lease_status(&lease);
    assert!(
        !matches!(&status, Ok(status) if status.state == LeaseState::Released),
        "the window reclaimed the lease: {status:?}"
    );
}

/// L3: a successor killed after Consume and before Activate returns the lease to released,
/// and a rollback claimant adopts the same publisher within grace.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_killed_after_consume_rolls_back() {
    killed_after("l3", "after-consume@1");
}

/// L4: a successor whose controller is killed after Activate, within grace, returns the lease
/// to released, and a rollback claimant adopts the same publisher.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_killed_after_activate_rolls_back() {
    killed_after("l4", "after-activate@1");
}

fn killed_after(label: &str, hold: &str) {
    let mut case = Case::start(
        label,
        Backend::Wayland,
        &format!("before-consume@1,{hold}"),
        0,
    );
    let before = case.copy_published("before the death");
    case.restart.defer_until_complete();
    let launch = case.restart.source.event("launch");
    let lease = lease(&launch);
    let record = case.restart.record();
    case.restart.source.release();
    case.restart.source.event("consumed");
    case.restart.source.event("hold");
    assert!(!case.restart.source.kill().success());
    assert!(
        fx::process_exists(before),
        "the publisher survives its controller"
    );
    wait_released(&lease, label);
    case.wait_paste("before the death");
    let ticket = case.claimant(&record, Direction::Rollback);
    assert_eq!(case.adopt(&lease, &ticket), before, "the same publisher");
}

/// L5: a rename while the successor is deferred revokes the epoch, so its Consume is refused
/// `retired`; another destination's claimant then claims and activates the lease within
/// grace, adopting the same publisher.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_retired_successor_leaves_the_lease_to_another_destination() {
    let mut case = Case::start("l5", Backend::Wayland, "before-consume@1", 0);
    let before = case.copy_published("before the rename");
    case.restart.defer_until_complete();
    let launch = case.restart.source.event("launch");
    let lease = lease(&launch);
    let record = case.restart.record();
    let renamed = format!("{SESSION}-renamed");
    let status = case
        .restart
        .fixture
        .command()
        .args(["--session", SESSION, "action", "rename-session", &renamed])
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "rename the session: {status}");
    case.restart.source.release();
    let decision = case.restart.source.event("decision");
    assert_eq!(decision.value["refusal"], "retired", "{decision:?}");
    case.restart.source.event("relinquished");
    assert!(case.restart.source.named("consumed").is_empty());
    wait_released(&lease, "after the retired decision");
    let ticket = case.claimant(&record, Direction::Forward);
    assert!(grant_of(&launch).0 < 2);
    assert_eq!(case.adopt(&lease, &ticket), before, "the same publisher");
}
