//! Real-process acceptance of the native update restart on Linux desktops, with the clipboard
//! publisher lease (#428, from #257 and #333), and of the native source update (#259). Each case
//! runs on a private headless sway, L1 also on a rootful Xwayland and S1 only there.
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
//! S1 is the source update (#259), on a rootful Xwayland. The window's installation starts
//! unprepared ([`Stage::Source`]): the coordinator streams it the stripped, marked real `yinz`
//! and prepares and publishes it, so the exec'd successor is the real `yinz`, not the shim, and
//! emits no progress lines. The case observes it through the journal, the inventories,
//! `/proc/<pid>/exe` and the desktop: the test types into its window with XTEST and reads the
//! window's pixels with GetImage.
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

use super::native_restart::{grant_of, shim_binary, Event, Restart, Stage};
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
        Self::start_staged(
            label,
            backend,
            holds,
            failures,
            Stage::Release(&shim_binary()),
        )
    }

    fn start_staged(
        label: &str,
        backend: Backend,
        holds: &str,
        failures: usize,
        stage: Stage<'_>,
    ) -> Self {
        let mut desktop = Desktop::sway(label);
        let display = (backend == Backend::X11).then(|| desktop.start_xwayland());
        let runtime = desktop.runtime.clone();
        let socket = desktop.socket_name.clone();
        let restart = Restart::start_on(
            "desktop",
            yinz_types::session_update::ReleaseChannel::Prerelease,
            holds,
            failures,
            stage,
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

/// The test's own X11 client of the rootful Xwayland: it finds a process's window, types into
/// it with XTEST and reads its drawn pixels (#259).
struct X11 {
    connection: x11rb::rust_connection::RustConnection,
    root: u32,
}

impl X11 {
    fn connect(display: &str) -> Self {
        let (connection, screen) = x11rb::connect(Some(display)).unwrap();
        let root = x11rb::connection::Connection::setup(&connection).roots[screen].root;
        Self { connection, root }
    }

    /// Wait for the viewable top-level window whose `_NET_WM_PID` is `pid`. There is no window
    /// manager, so winit's windows are the root's children.
    fn window_of(&self, pid: u32) -> u32 {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, MapState};
        let atom = self
            .connection
            .intern_atom(false, b"_NET_WM_PID")
            .unwrap()
            .reply()
            .unwrap()
            .atom;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let children = self
                .connection
                .query_tree(self.root)
                .unwrap()
                .reply()
                .unwrap()
                .children;
            let found = children.into_iter().find(|&window| {
                let viewable = self
                    .connection
                    .get_window_attributes(window)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .is_some_and(|attributes| attributes.map_state == MapState::VIEWABLE);
                let owner = self
                    .connection
                    .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 1)
                    .ok()
                    .and_then(|cookie| cookie.reply().ok())
                    .and_then(|reply| reply.value32().and_then(|mut values| values.next()));
                viewable && owner == Some(pid)
            });
            if let Some(window) = found {
                return window;
            }
            assert!(
                Instant::now() < deadline,
                "process {pid} mapped no X11 window"
            );
            std::thread::park_timeout(Duration::from_millis(20));
        }
    }

    /// Focus `window` and type `text` with XTEST: printable ASCII, `\x1b` (Escape) and `\r`
    /// (Return), each an unshifted key of the server's keymap.
    fn type_into(&self, window: u32, text: &str) {
        use x11rb::protocol::{
            xproto::{ConnectionExt as _, InputFocus, KEY_PRESS_EVENT, KEY_RELEASE_EVENT},
            xtest::ConnectionExt as _,
        };
        let setup = x11rb::connection::Connection::setup(&self.connection);
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let mapping = self
            .connection
            .get_keyboard_mapping(first, last - first + 1)
            .unwrap()
            .reply()
            .unwrap();
        let per = usize::from(mapping.keysyms_per_keycode);
        self.connection
            .set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME)
            .unwrap();
        for character in text.chars() {
            let keysym = match character {
                '\x1b' => 0xff1b,
                '\r' => 0xff0d,
                ' '..='~' => u32::from(character),
                other => panic!("cannot type {other:?}"),
            };
            let index = mapping
                .keysyms
                .chunks(per)
                .position(|keysyms| keysyms.first() == Some(&keysym))
                .unwrap_or_else(|| panic!("no unshifted key types {character:?}"));
            let code = first + u8::try_from(index).unwrap();
            for event in [KEY_PRESS_EVENT, KEY_RELEASE_EVENT] {
                self.connection
                    .xtest_fake_input(event, code, x11rb::CURRENT_TIME, self.root, 0, 0, 0)
                    .unwrap();
            }
        }
        // A round trip: the server has processed every fake event.
        self.connection.get_input_focus().unwrap().reply().unwrap();
    }

    /// How many of `window`'s on-screen pixels are within `tolerance` of `rgb`.
    fn pixels(&self, window: u32, rgb: [u8; 3], tolerance: u8) -> usize {
        use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder};
        let setup = x11rb::connection::Connection::setup(&self.connection);
        let screen = setup
            .roots
            .iter()
            .find(|screen| screen.root == self.root)
            .unwrap();
        let geometry = self
            .connection
            .get_geometry(window)
            .unwrap()
            .reply()
            .unwrap();
        // GetImage needs a rectangle inside the screen.
        let width = (i32::from(screen.width_in_pixels) - i32::from(geometry.x.max(0)))
            .min(i32::from(geometry.width));
        let height = (i32::from(screen.height_in_pixels) - i32::from(geometry.y.max(0)))
            .min(i32::from(geometry.height));
        assert!(
            width > 0 && height > 0,
            "the window is off screen: {geometry:?}"
        );
        let image = self
            .connection
            .get_image(
                ImageFormat::Z_PIXMAP,
                window,
                0,
                0,
                u16::try_from(width).unwrap(),
                u16::try_from(height).unwrap(),
                !0,
            )
            .unwrap()
            .reply()
            .unwrap();
        let visual = screen
            .allowed_depths
            .iter()
            .flat_map(|depth| depth.visuals.iter())
            .find(|visual| visual.visual_id == image.visual)
            .unwrap();
        let bits = setup
            .pixmap_formats
            .iter()
            .find(|format| format.depth == image.depth)
            .unwrap()
            .bits_per_pixel;
        assert!(
            bits == 32
                && setup.image_byte_order == ImageOrder::LSB_FIRST
                && (visual.red_mask, visual.green_mask, visual.blue_mask)
                    == (0xff0000, 0xff00, 0xff),
            "unexpected pixel format: {bits} bpp, {:?}, {visual:?}",
            setup.image_byte_order
        );
        let close = |a: u8, b: u8| a.abs_diff(b) <= tolerance;
        image
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| {
                close(pixel[2], rgb[0]) && close(pixel[1], rgb[1]) && close(pixel[0], rgb[2])
            })
            .count()
    }
}

/// A pane's pid, from the file its script writes when it starts.
fn pane_pid(root: &Path, name: &str) -> i32 {
    let path = root.join(name);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(pid) = fs::read_to_string(&path)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

/// The background colour the typed line selects. No theme draws it.
const PROBE: [u8; 3] = [19, 197, 122];

/// S1 (#259): a source update ("Update Yinz from local main") replaces a local native window
/// with the pinned build. The artifact is the stripped, marked real `yinz` of
/// `source_fixture_release`, shared by the server and the window's separate installation, which
/// starts with nothing prepared: the coordinator streams the artifact to the window's own
/// participant, prepares and publishes it there, and the window execs it. Its successor is the
/// real `yinz`, not the shim. Readiness (`verify_source_readiness`) accepts the replacement
/// server and the promoted successor only with the pinned digest. Afterwards the installed and
/// running digests agree, the panes' processes are the same, the successor's keyboard input
/// reaches a pane and the pane's output is drawn in the successor's window, and the successor's
/// clipboard serves a pane's copy.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_restart_desktop_source_update_runs_the_pinned_build() {
    use crate::live_update::artifacts::{archive_path, digest_file};
    use std::os::unix::fs::MetadataExt;
    let case = Case::start_staged("s1-x11", Backend::X11, "", 0, Stage::Source);
    let restart = &case.restart;
    let root = restart.fixture.root.path();
    let panes = [
        pane_pid(root, "first-input.pid"),
        pane_pid(root, "second-input.pid"),
    ];
    let source = restart.source.pid();
    let installed = fs::metadata(&restart.window.executable).unwrap().ino();
    let artifact = restart.release.source.as_ref().unwrap().artifacts[0].clone();
    assert_ne!(
        digest_file(&restart.window.executable).unwrap(),
        artifact.binary_sha256,
        "the window starts from another image"
    );

    restart.coordinate(None, false);

    // (1) Complete with the window restarted: readiness verified both source identities.
    let journal = restart.journal();
    assert_eq!(journal.phase, Phase::Complete, "{journal:?}");
    assert!(journal.restarted_clients.contains(&restart.native));
    assert!(journal.restart_required.is_empty(), "{journal:?}");
    // (2) The artifact was streamed to the window's own installation.
    let received =
        archive_path(&restart.window.data(), &restart.operation, &artifact.target).unwrap();
    assert_eq!(digest_file(&received).unwrap(), artifact.sha256);
    // (3) The installed and running digests are the pinned executable's.
    assert_ne!(
        fs::metadata(&restart.window.executable).unwrap().ino(),
        installed,
        "Publish installed a new inode"
    );
    assert_eq!(
        digest_file(&restart.window.executable).unwrap(),
        artifact.binary_sha256
    );
    assert_eq!(restart.source.pid(), source, "a real execve");
    assert_eq!(
        digest_file(Path::new(&format!("/proc/{source}/exe"))).unwrap(),
        artifact.binary_sha256,
        "the window process runs the pinned executable"
    );
    assert_eq!(
        super::native_restart::running_image(source),
        yinz_client::update::resume::ExecutableIdentity::of_path(&restart.window.executable)
            .unwrap(),
        "the window process runs the published installation"
    );
    let inventory = restart.inventory();
    assert_eq!(
        inventory.running_binary_sha256.as_deref(),
        Some(artifact.binary_sha256.as_str())
    );
    let resumed = restart.resumed();
    assert_eq!(resumed.len(), 1, "{inventory:?}");
    let successor = inventory
        .clients
        .iter()
        .find(|client| client.id == resumed[0])
        .unwrap();
    assert!(
        successor.native_update && successor.supports_source_update,
        "{successor:?}"
    );
    // The successor's own participant attests its running image's source identity.
    let attested: Installation =
        serde_json::from_value(Peer::connect(&restart.fixture.socket()).participant(
            &restart.operation,
            successor.id,
            ParticipantRequest::Inventory,
        ))
        .unwrap();
    assert_eq!(attested.executable, restart.window.executable);
    assert_eq!(
        attested.capabilities.source_binary_sha256.as_deref(),
        Some(artifact.binary_sha256.as_str())
    );
    assert!(attested.capabilities.native_source_update);
    // (4) The panes' processes survived the update unchanged.
    assert_eq!(
        [
            pane_pid(root, "first-input.pid"),
            pane_pid(root, "second-input.pid")
        ],
        panes
    );
    for pid in panes {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None)
            .expect("the pane process survives the source update");
    }
    // (5) Input and output, before any other pane opens: the line typed into the successor's
    // window reaches the first pane, whose echo selects a background colour, and the window
    // draws it.
    let x11 = X11::connect(case.desktop.display.as_deref().unwrap());
    let window = x11.window_of(source);
    assert_eq!(
        x11.pixels(window, PROBE, 8),
        0,
        "nothing draws the probe colour yet"
    );
    let line = format!(
        "\x1b[48;2;{};{};{}m{}x259",
        PROBE[0],
        PROBE[1],
        PROBE[2],
        " ".repeat(24)
    );
    x11.type_into(window, &format!("{line}\r"));
    let input = root.join("first-input");
    let deadline = Instant::now() + TIMEOUT;
    while !fs::read_to_string(&input).is_ok_and(|text| text.contains(&line)) {
        assert!(
            Instant::now() < deadline,
            "the typed line never reached the pane: {:?}",
            fs::read_to_string(&input)
        );
        std::thread::park_timeout(Duration::from_millis(20));
    }
    // 24 cells of the colour, at least a few pixels each.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let drawn = x11.pixels(window, PROBE, 8);
        if drawn >= 24 * 16 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the window drew {drawn} pixels of the echoed colour"
        );
        std::thread::park_timeout(Duration::from_millis(50));
    }
    // (6) The successor's clipboard serves a pane's copy.
    case.copy("after the source update");
    case.wait_paste("after the source update");
}
