//! The opt-in clipboard publisher on private headless desktops: the real `yinz` binary serves
//! selections, and independent clients (wl-clipboard, x11rb connections) read them.
//!
//! Run with:
//! `cargo x test -- -p yinz --test native_terminal --run-ignored only -j 4
//!  -E 'test(/native_clipboard_publisher_/)' --no-tests fail`
use super::desktop_fixture::{bounded_output, Desktop};
use super::*;
use std::io::Read;
use yinz_native_terminal::clipboard_fixture::{
    self as fx,
    ClipboardTarget::{self, Primary, Regular},
    FixtureBinding, FixtureHandle, RawPublisher, Reply,
};

const SESSION: &str = "clipboard";
const WAIT: Duration = Duration::from_secs(15);
const MIB: usize = 1 << 20;

fn yinz() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_yinz"))
}

/// Exactly `len` bytes of mixed one- to four-byte UTF-8.
fn multibyte(len: usize) -> String {
    let mut text = String::with_capacity(len);
    for character in ['a', 'é', '漢', '🦀'].into_iter().cycle() {
        if text.len() + character.len_utf8() > len {
            break;
        }
        text.push(character);
    }
    while text.len() < len {
        text.push('z');
    }
    text
}

fn wait_until<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(25));
    }
}

/// Read a Wayland selection as an independent client.
pub(super) fn wl_paste(runtime: &Path, socket_name: &str, primary: bool) -> Option<String> {
    let mut command = Command::new("wl-paste");
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("XDG_RUNTIME_DIR", runtime)
        .env("WAYLAND_DISPLAY", socket_name)
        .stdin(Stdio::null())
        .args(["-n", "-t", "text/plain;charset=utf-8"]);
    if primary {
        command.arg("-p");
    }
    let output = bounded_output(&mut command, Duration::from_secs(10));
    output
        .status
        .success()
        .then(|| String::from_utf8(output.stdout).unwrap())
}

pub(super) fn x11_text(display: &str, target: ClipboardTarget) -> Option<String> {
    fx::x11_read(display, target, WAIT).unwrap().text
}

/// A wl-paste whose output is read only when the test asks, or never.
struct HeldPaste(Option<Child>);

impl HeldPaste {
    fn start(desktop: &Desktop) -> Self {
        let mut command = desktop.wayland_client("wl-paste");
        command
            .args(["-n", "-t", "text/plain;charset=utf-8"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Self(Some(command.spawn().unwrap()))
    }

    /// Drain the output now; the bytes the publisher delivered.
    fn finish(mut self) -> Vec<u8> {
        let mut child = self.0.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stdout.read_to_end(&mut bytes);
            bytes
        });
        let deadline = Instant::now() + WAIT;
        while child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "a held wl-paste never finished");
            std::thread::park_timeout(Duration::from_millis(10));
        }
        reader.join().unwrap()
    }
}

impl Drop for HeldPaste {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn settle(handle: &FixtureHandle, target: ClipboardTarget) {
    let owned = handle.settle(WAIT).expect("the publisher settles");
    assert!(owned.contains(&target), "{target:?} is owned: {owned:?}");
}

fn publisher_pid(handle: &FixtureHandle) -> u32 {
    handle.pid().expect("a running publisher")
}

fn wait_fds(pid: u32, what: &str, ready: impl Fn(usize) -> bool) -> usize {
    wait_until(what, || {
        let count = fx::fd_count(pid).unwrap();
        ready(count).then_some(count)
    })
}

// (a) X11 offers above the core request limit go through INCR with exact bytes.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_x11_incr_serves_exact_bytes() {
    let mut desktop = Desktop::sway("incr");
    let display = desktop.start_xwayland();
    let core_limit = fx::x11_read(&display, Regular, WAIT).unwrap().core_limit;
    let handle = FixtureHandle::new(yinz(), &FixtureBinding::x11(&display).unwrap()).unwrap();
    for (label, text, incr) in [
        ("1 MiB multibyte", multibyte(MIB), true),
        ("core limit - 31", "x".repeat(core_limit - 31), true),
        ("200 bytes", "y".repeat(200), false),
    ] {
        handle.copy(Regular, &text);
        settle(&handle, Regular);
        let read = fx::x11_read(&display, Regular, WAIT).unwrap();
        assert_eq!(read.incr, incr, "{label}: INCR");
        assert_eq!(read.core_limit, core_limit, "{label}");
        assert!(
            read.text.as_deref() == Some(text.as_str()),
            "{label}: exact bytes"
        );
        if text.len() == MIB {
            assert!(
                text.len() > read.core_limit,
                "{label} exceeds the core limit"
            );
        }
    }
}

// (a) A stalled INCR reader never blocks other readers or later copies.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_x11_stalled_incr_reader_is_isolated() {
    let mut desktop = Desktop::sway("stall");
    let display = desktop.start_xwayland();
    let handle = FixtureHandle::new(yinz(), &FixtureBinding::x11(&display).unwrap()).unwrap();
    let text = multibyte(MIB);
    handle.copy(Regular, &text);
    settle(&handle, Regular);
    let stalled = {
        let display = display.clone();
        std::thread::spawn(move || fx::x11_stall_incr(&display, Regular, Duration::from_secs(3)))
    };
    assert_eq!(x11_text(&display, Regular).as_deref(), Some(text.as_str()));
    handle.copy(Regular, "after the stall");
    settle(&handle, Regular);
    assert_eq!(
        x11_text(&display, Regular).as_deref(),
        Some("after the stall")
    );
    assert!(
        stalled.join().unwrap().unwrap(),
        "the stalled read used INCR"
    );
}

// (b) A canceled partial write keeps the owned offer; closing control releases and exits.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_x11_canceled_write_keeps_offer() {
    let mut desktop = Desktop::sway("cancel");
    let display = desktop.start_xwayland();
    let binding = FixtureBinding::x11(&display).unwrap();
    let mut publisher = RawPublisher::spawn(yinz(), &binding).unwrap();
    publisher.write(Regular, 1, "offer A").unwrap();
    assert_eq!(
        publisher.reply_skipping_idle(WAIT).unwrap(),
        Reply::Written { id: 1, outcome: 0 }
    );
    publisher
        .partial_write(Regular, 2, 100, b"offer B, cu")
        .unwrap();
    // The publisher discards the frame only once its deadline passes; that is the behavior.
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(x11_text(&display, Regular).as_deref(), Some("offer A"));
    publisher.close();
    assert!(
        publisher.wait_exit(WAIT),
        "the publisher exits on control EOF"
    );
    assert_eq!(fx::x11_owner(&display, Regular).unwrap(), 0, "released");
}

/// (c) After a competing owner takes the selection: a copy racing the Idle handshake is
/// served, and once the publisher has shut down the next copy respawns and reclaims.
fn competing_owner(handle: &FixtureHandle, take: impl Fn(&str), read: impl Fn() -> Option<String>) {
    handle.copy(Regular, "ours");
    settle(handle, Regular);
    take("rival one");
    handle.copy(Regular, "racing the idle");
    settle(handle, Regular);
    assert_eq!(read().as_deref(), Some("racing the idle"));

    let first = publisher_pid(handle);
    take("rival two");
    wait_until("the idle publisher to shut down", || {
        (handle.pid().is_none() && !fx::process_exists(first)).then_some(())
    });
    handle.copy(Regular, "reclaimed");
    settle(handle, Regular);
    assert_ne!(publisher_pid(handle), first, "a fresh publisher");
    assert_eq!(read().as_deref(), Some("reclaimed"));
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_x11_competing_owner_respawns() {
    let mut desktop = Desktop::sway("rival-x11");
    let display = desktop.start_xwayland();
    let handle = FixtureHandle::new(yinz(), &FixtureBinding::x11(&display).unwrap()).unwrap();
    competing_owner(
        &handle,
        |_| fx::x11_take(&display, Regular).unwrap(),
        || x11_text(&display, Regular),
    );
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_wayland_competing_owner_respawns() {
    let desktop = Desktop::sway("rival-wl");
    let binding = FixtureBinding::wayland(&desktop.runtime, &desktop.socket_name).unwrap();
    let handle = FixtureHandle::new(yinz(), &binding).unwrap();
    let rivals = std::cell::RefCell::new(Vec::new());
    competing_owner(
        &handle,
        |text| {
            rivals
                .borrow_mut()
                .push(desktop.competing_copy(false, text));
            wait_until("the rival to own the selection", || {
                (desktop.paste(false).as_deref() == Some(text)).then_some(())
            });
        },
        || desktop.paste(false),
    );
}

// (d) Both selections, read by independent clients.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_serves_clipboard_and_primary() {
    let mut desktop = Desktop::sway("targets");
    let display = desktop.start_xwayland();
    let x11 = FixtureHandle::new(yinz(), &FixtureBinding::x11(&display).unwrap()).unwrap();
    x11.copy(Regular, "x11 clipboard ✓");
    x11.copy(Primary, "x11 primary ✓");
    settle(&x11, Primary);
    assert_eq!(
        x11_text(&display, Regular).as_deref(),
        Some("x11 clipboard ✓")
    );
    assert_eq!(
        x11_text(&display, Primary).as_deref(),
        Some("x11 primary ✓")
    );

    let binding = FixtureBinding::wayland(&desktop.runtime, &desktop.socket_name).unwrap();
    assert_eq!(
        binding.describe()["primary"],
        true,
        "{}",
        binding.describe()
    );
    let wayland = FixtureHandle::new(yinz(), &binding).unwrap();
    wayland.copy(Regular, "wayland clipboard ✓");
    wayland.copy(Primary, "wayland primary ✓");
    settle(&wayland, Primary);
    assert_eq!(desktop.paste(false).as_deref(), Some("wayland clipboard ✓"));
    assert_eq!(desktop.paste(true).as_deref(), Some("wayland primary ✓"));
}

// (e) A takeover while a healthy and a stalled paste are in flight.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_wayland_takeover_bounds_transfers() {
    let desktop = Desktop::sway("takeover");
    let binding = FixtureBinding::wayland(&desktop.runtime, &desktop.socket_name).unwrap();
    let handle = FixtureHandle::new(yinz(), &binding).unwrap();
    let text = multibyte(MIB);
    handle.copy(Regular, &text);
    // A PRIMARY offer keeps the publisher running after CLIPBOARD is taken.
    handle.copy(Primary, "kept");
    settle(&handle, Primary);
    let pid = publisher_pid(&handle);
    let baseline = fx::fd_count(pid).unwrap();
    let stalled = HeldPaste::start(&desktop);
    let healthy = HeldPaste::start(&desktop);
    wait_fds(pid, "both transfers in flight", |count| {
        count >= baseline + 2
    });
    let _rival = desktop.competing_copy(false, "rival");
    wait_until("the rival to own the selection", || {
        (desktop.paste(false).as_deref() == Some("rival")).then_some(())
    });
    assert!(
        healthy.finish() == text.as_bytes(),
        "the healthy paste got exact bytes"
    );
    wait_fds(pid, "the stalled transfer to close", |count| {
        count == baseline
    });
    drop(stalled);
    assert_eq!(desktop.paste(true).as_deref(), Some("kept"));
    assert_eq!(handle.pid(), Some(pid));
}

// (f) A local replacement while old pastes are in flight.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_wayland_replacement_keeps_old_transfers() {
    let desktop = Desktop::sway("replace");
    let binding = FixtureBinding::wayland(&desktop.runtime, &desktop.socket_name).unwrap();
    let handle = FixtureHandle::new(yinz(), &binding).unwrap();
    let old = multibyte(MIB);
    handle.copy(Regular, &old);
    settle(&handle, Regular);
    let pid = publisher_pid(&handle);
    let baseline = fx::fd_count(pid).unwrap();
    let stalled = HeldPaste::start(&desktop);
    let healthy = HeldPaste::start(&desktop);
    wait_fds(pid, "both old transfers in flight", |count| {
        count >= baseline + 2
    });
    handle.copy(Regular, "new");
    settle(&handle, Regular);
    assert_eq!(desktop.paste(false).as_deref(), Some("new"));
    assert!(
        healthy.finish() == old.as_bytes(),
        "the old paste got old bytes"
    );
    wait_fds(pid, "the stalled transfer to close", |count| {
        count == baseline
    });
    drop(stalled);
    assert_eq!(desktop.paste(false).as_deref(), Some("new"));
}

// (i) Lease handoff (#333): served while released, then claimed and activated by a new
// controller; or, unclaimed, the orphan retires at its deadline.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_handoff_adopts_or_releases() {
    use yinz_client::update::resume::{Direction, ExecutableIdentity, Executables};
    const CLIENT: u32 = 5;
    let desktop = Desktop::sway("handoff");
    let binding = FixtureBinding::wayland(&desktop.runtime, &desktop.socket_name).unwrap();
    let root = tempfile::tempdir().unwrap();
    let running = ExecutableIdentity::of_path(yinz()).unwrap();
    let executables = Executables {
        forward: running,
        rollback: running,
    };
    let grant = |generation: u32| yinz_types::update_client::NativeClaim {
        attempt: uuid::Uuid::from_u128(u128::from(generation)),
        generation,
        destination: yinz_types::session_update::ServerIdentity {
            server_pid: 1,
            server_instance: "handoff".into(),
        },
    };
    let lease_for = |handle: &FixtureHandle, grace: Duration| {
        let operation = uuid::Uuid::new_v4();
        let lease = handle.prepare(operation, grace, root.path()).unwrap();
        let mut record =
            fx::write_leased_record(root.path(), operation, CLIENT, &lease, "", executables)
                .unwrap();
        let ticket = record.authorize(Direction::Forward, &grant(1)).unwrap();
        (lease, record, ticket)
    };

    let handle = FixtureHandle::new(yinz(), &binding).unwrap();
    handle.copy(Regular, "across the handoff");
    settle(&handle, Regular);
    let pid = publisher_pid(&handle);
    let (lease, record, ticket) = lease_for(&handle, Duration::from_secs(120));
    assert!(handle.release(&record.path(), CLIENT).is_ok());
    assert_eq!(desktop.paste(false).as_deref(), Some("across the handoff"));
    let claim = fx::claim_lease(&lease, &ticket, &binding.desktop().unwrap()).unwrap();
    assert_eq!(claim.pid(), pid);
    assert_eq!(claim.owned(), vec![Regular]);
    let adopted = claim.activate(&binding).unwrap();
    assert_eq!(adopted.pid(), Some(pid));
    adopted.close_recovery().unwrap();
    assert_eq!(desktop.paste(false).as_deref(), Some("across the handoff"));
    adopted.copy(Regular, "after adoption");
    settle(&adopted, Regular);
    assert_eq!(desktop.paste(false).as_deref(), Some("after adoption"));
    drop(adopted);
    assert!(
        fx::wait_child_exit(pid, WAIT),
        "the adopted publisher exits after Shutdown"
    );
    let _ = record.discard();

    let handle = FixtureHandle::new(yinz(), &binding).unwrap();
    handle.copy(Regular, "abandoned");
    settle(&handle, Regular);
    let pid = publisher_pid(&handle);
    let (lease, record, _ticket) = lease_for(&handle, Duration::from_millis(1500));
    assert!(handle.release(&record.path(), CLIENT).is_ok());
    assert!(
        fx::wait_child_exit(pid, WAIT),
        "an unclaimed orphan retires at its deadline"
    );
    assert!(!lease.endpoint.parent().unwrap().exists());
    // Retiring destroys its own source, which clears only a selection it still holds.
    assert_eq!(desktop.paste(false), None);
}

// Real windows: the production window, its backend choice and its binding.

#[derive(Debug, serde::Deserialize)]
struct BindingObservation {
    context: serde_json::Value,
    refused: Option<String>,
    publisher: String,
}

fn osc52(selection: char, text: &str) -> String {
    use base64::Engine;
    format!(
        "\u{1b}]52;{selection};{}\u{7}",
        base64::engine::general_purpose::STANDARD.encode(text)
    )
}

struct RealWindow {
    fixture: NativeFixture,
    child: GuardedChild,
    binding: BindingObservation,
}

impl RealWindow {
    /// A real opted-in (or not) window whose pane repeatedly writes `text` with OSC 52 `c`.
    fn open(env: &[(&str, &OsStr)], extra: &str, publisher: bool, text: &str) -> Self {
        let fixture = NativeFixture::new();
        fs::write(
            &fixture.config,
            format!(
                "detachable_panes false\nload_plugins clear-defaults=true\npane_frames false\n\
                 {extra}\nterminal {{ clipboard_publisher {publisher}; initial_columns 80; \
                 initial_rows 24; system_fonts false; }}\n"
            ),
        )
        .unwrap();
        let script = fixture.fixture.path().join("osc52.sh");
        fs::write(
            &script,
            format!(
                "stty -echo\nprintf 'clipboard-window-ready'\nwhile :; do printf '%s' '{}'; sleep 1; done\n",
                osc52('c', text)
            ),
        )
        .unwrap();
        fs::write(
            &fixture.layout,
            format!(
                "layout {{ pane command=\"/bin/sh\" {{ args \"{}\"; }}; }}",
                script.display()
            ),
        )
        .unwrap();
        let path = fixture.fixture.path().join("window.frames");
        let mut command = fixture.terminal(SESSION, true, &path);
        command.args(["--duration-secs", "120"]);
        for key in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "WAYLAND_SOCKET",
            "XDG_RUNTIME_DIR",
        ] {
            command.env_remove(key);
        }
        for (key, value) in env {
            command.env(key, value);
        }
        command
            .stdout(Stdio::null())
            .stderr(fs::File::create(fixture.fixture.path().join("window.stderr")).unwrap());
        let mut child = GuardedChild::spawn(&mut command);
        let binding = while_running(
            child.child(),
            "a clipboard binding",
            yinz_test_support::default_timeout(),
            || {
                fixture.log_text().lines().rev().find_map(|line| {
                    let (_, json) = line.split_once("native clipboard binding ")?;
                    serde_json::from_str::<BindingObservation>(json.trim()).ok()
                })
            },
        );
        Self {
            fixture,
            child,
            binding,
        }
    }

    /// The backend winit chose; the observation follows the binding line.
    fn backend(&mut self) -> String {
        let fixture = &self.fixture;
        while_running(self.child.child(), "a window observation", WAIT, || {
            fixture.log_text().lines().rev().find_map(|line| {
                let (_, json) = line.split_once("native window observation ")?;
                serde_json::from_str::<WindowObservation>(json.trim()).ok()
            })
        })
        .backend
    }

    /// Wait for `read` to return `text` while the window runs.
    fn wait_served(&mut self, what: &str, read: impl Fn() -> Option<String>, text: &str) {
        while_running(self.child.child(), what, WAIT, || {
            (read().as_deref() == Some(text)).then_some(())
        });
    }

    fn close(self) {
        self.fixture.action(SESSION, &["detach"]);
        let _ = self.child.wait_with_output();
    }
}

use std::ffi::OsStr;

// (g) The window binds through its own connection, not unrelated environment.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_real_window_binds_its_own_connection() {
    let mut desktop = Desktop::sway("bind-a");
    let display = desktop.start_xwayland();
    let other = Desktop::sway("bind-b");
    let text = "bound through the window ✓";

    let mut window = RealWindow::open(
        &[
            ("DISPLAY", OsStr::new(&display)),
            ("WAYLAND_DISPLAY", OsStr::new(&desktop.socket_name)),
            ("XDG_RUNTIME_DIR", desktop.runtime.as_os_str()),
        ],
        "",
        true,
        text,
    );
    assert_eq!(window.backend(), "wayland");
    let context = &window.binding.context;
    assert_eq!(window.binding.refused, None, "{context}");
    assert_eq!(window.binding.publisher, "on");
    assert_eq!(context["backend"], "wayland", "{context}");
    assert_eq!(
        context["socket"].as_str().map(PathBuf::from),
        Some(desktop.socket()),
        "{context}"
    );
    assert_eq!(context["seat"]["name"], "seat0", "{context}");
    window.wait_served("the window's copy on A", || desktop.paste(false), text);
    assert_eq!(
        wl_paste(&other.runtime, &other.socket_name, false),
        None,
        "B"
    );
    assert_eq!(x11_text(&display, Regular), None, "the X fixture");
    window.close();

    let mut window = RealWindow::open(
        &[
            ("DISPLAY", OsStr::new(&display)),
            ("XDG_RUNTIME_DIR", desktop.runtime.as_os_str()),
        ],
        "",
        true,
        text,
    );
    assert_eq!(window.backend(), "x11");
    assert_eq!(window.binding.context["backend"], "x11");
    assert_eq!(window.binding.context["display"], display.as_str());
    window.wait_served(
        "the window's copy on X11",
        || x11_text(&display, Regular),
        text,
    );
    window.close();
}

// (h) copy_clipboard primary re-routes a pane's OSC 52 `c` to PRIMARY.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_real_window_copy_clipboard_primary() {
    let desktop = Desktop::sway("primary");
    let text = "routed to primary ✓";
    let mut window = RealWindow::open(
        &[
            ("WAYLAND_DISPLAY", OsStr::new(&desktop.socket_name)),
            ("XDG_RUNTIME_DIR", desktop.runtime.as_os_str()),
        ],
        "copy_clipboard \"primary\"",
        true,
        text,
    );
    assert_eq!(window.binding.publisher, "on");
    window.wait_served("the PRIMARY copy", || desktop.paste(true), text);
    assert_eq!(desktop.paste(false), None, "CLIPBOARD unchanged");
    window.close();
}

// (h') The default arboard path writes PRIMARY too.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_real_window_default_path_writes_primary() {
    let mut desktop = Desktop::sway("arboard");
    let display = desktop.start_xwayland();
    let text = "arboard primary ✓";
    let mut window = RealWindow::open(
        &[("DISPLAY", OsStr::new(&display))],
        "copy_clipboard \"primary\"",
        false,
        text,
    );
    assert_eq!(window.binding.publisher, "off");
    window.wait_served(
        "the arboard PRIMARY copy",
        || x11_text(&display, Primary),
        text,
    );
    assert_eq!(x11_text(&display, Regular), None, "CLIPBOARD unchanged");
    window.close();
}

// In-window paste gestures through the App driver, which a headless seat cannot deliver.

const DRIVER: &str = "YINZ_CLIPBOARD_DRIVER";
const DRIVER_BINDING: &str = "YINZ_CLIPBOARD_DRIVER_BINDING";

fn drive_window(binding: &str) {
    let fixture = NativeFixture::new();
    let root = fixture.fixture.path();
    fs::write(
        &fixture.config,
        "detachable_panes false\nload_plugins clear-defaults=true\npane_frames false\n\
         copy_clipboard \"primary\"\nterminal { clipboard_publisher true; system_fonts false; }\n",
    )
    .unwrap();
    let script = root.join("record.py");
    fs::write(
        &script,
        "import os, sys, tty\ntty.setraw(0)\nout = open(sys.argv[1], 'ab', buffering=0)\n\
         sys.stdout.write('SELECTME clip-ready\\r\\n'); sys.stdout.flush()\n\
         while True:\n    c = os.read(0, 65536)\n    if not c: break\n    out.write(c)\n",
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
        SESSION,
        &mut fixture.headless_terminal(SESSION, true, &capture),
        &capture,
        "pane ready",
        |recording| recording.grid_and_marker("clip-ready").is_some(),
    );
    let mut driver = Command::new(std::env::current_exe().unwrap());
    fixture.fixture.inherit(&mut driver);
    driver
        .args([
            "--exact",
            "clipboard_publisher::clipboard_fixture_helper_window_driver",
            "--ignored",
            "--nocapture",
        ])
        .env(DRIVER, root)
        .env(DRIVER_BINDING, binding)
        .env("YINZ_SOCKET_DIR", fixture.fixture.socket_dir())
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("tmp"))
        .env("YINZ_TEST_CACHE_DIR", &fixture.cache)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let ["refused", display] = binding.split(' ').collect::<Vec<_>>().as_slice() {
        // The window's in-process system clipboard reaches only the private display.
        for key in [
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "WAYLAND_SOCKET",
            "XDG_RUNTIME_DIR",
        ] {
            driver.env_remove(key);
        }
        driver.env("DISPLAY", display);
    }
    let output = GuardedChild::spawn(&mut driver).wait_with_output().unwrap();
    let ran = String::from_utf8_lossy(&output.stdout).contains("1 passed");
    assert_success(output);
    assert!(ran, "the clipboard window driver must run");
}

// (a), (d), (h) on X11 through the window's own handlers.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_x11_window_pastes() {
    let mut desktop = Desktop::sway("driver-x11");
    let display = desktop.start_xwayland();
    drive_window(&format!("x11 {display}"));
}

// (d), (h) on Wayland through the window's own handlers.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_wayland_window_pastes() {
    let desktop = Desktop::sway("driver-wl");
    drive_window(&format!(
        "wayland {} {}",
        desktop.runtime.display(),
        desktop.socket_name
    ));
}

// (g) A refused binding keeps the in-process system clipboard `clipboard_publisher false`
// uses: copies reach other programs and pastes read them, with no publisher.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_publisher_refused_binding_keeps_the_system_clipboard() {
    let mut desktop = Desktop::sway("driver-refused");
    let display = desktop.start_xwayland();
    drive_window(&format!("refused {display}"));
}

/// Runs inside the fixture's socket namespace, started by `drive_window`.
#[test]
#[ignore = "driven under the real fixture's socket namespace"]
fn clipboard_fixture_helper_window_driver() {
    let root = PathBuf::from(std::env::var_os(DRIVER).unwrap());
    let spec = std::env::var(DRIVER_BINDING).unwrap();
    let parts: Vec<&str> = spec.split(' ').collect();
    let (binding, read): (
        FixtureBinding,
        Box<dyn Fn(ClipboardTarget) -> Option<String>>,
    ) = match parts.as_slice() {
        ["x11", display] => {
            let display = display.to_string();
            (
                FixtureBinding::x11(&display).unwrap(),
                Box::new(move |target| x11_text(&display, target)),
            )
        },
        ["wayland", runtime, name] => {
            let (runtime, name) = (PathBuf::from(runtime), name.to_string());
            (
                FixtureBinding::wayland(&runtime, &name).unwrap(),
                Box::new(move |target| wl_paste(&runtime, &name, target == Primary)),
            )
        },
        ["refused", display] => {
            let display = display.to_string();
            (
                FixtureBinding::refused("the fixture refuses this desktop"),
                Box::new(move |target| x11_text(&display, target)),
            )
        },
        other => panic!("unknown driver binding {other:?}"),
    };
    let refused = parts[0] == "refused";
    let opts = yinz_cli::args::CliArgs {
        config: Some(root.join("config.kdl")),
        config_dir: Some(root.join("config-dir")),
        data_dir: Some(root.join("data")),
        ..Default::default()
    };
    let mut live = fx::LiveClipboard::open(opts, SESSION, &binding, yinz(), refused).unwrap();
    live.wait_for("clip-ready", WAIT).unwrap();
    assert!(!live.in_memory(), "no private in-memory clipboard");
    let received = root.join("received");
    let mut expected = Vec::new();
    let mut expect = |live: &mut fx::LiveClipboard, what: &str, text: &str| {
        expected.extend_from_slice(text.as_bytes());
        live.pump_until(what, WAIT, |_| {
            fs::read(&received).unwrap_or_default().len() >= expected.len()
        })
        .unwrap();
        assert!(
            fs::read(&received).unwrap() == expected,
            "{what}: exact bytes"
        );
    };

    if parts[0] == "x11" {
        // Pasted immediately, before the publisher has acknowledged the copy.
        let big = multibyte(MIB);
        live.copy(Regular, &big);
        live.paste_shortcut().unwrap();
        expect(&mut live, "the 1 MiB paste", &big);
        assert!(fx::x11_read(parts[1], Regular, WAIT).unwrap().incr);
    }

    live.copy(Regular, "regular ✓");
    live.copy(Primary, "primary ✓");
    live.pump_until("independent reads", WAIT, |_| {
        read(Regular).as_deref() == Some("regular ✓")
            && read(Primary).as_deref() == Some("primary ✓")
    })
    .unwrap();
    if refused {
        assert_eq!(
            live.publisher_pid(),
            None,
            "no publisher on a refused desktop"
        );
    } else {
        assert!(live.publisher_pid().is_some(), "served by the publisher");
    }
    live.paste_shortcut().unwrap();
    expect(&mut live, "Ctrl+Shift+V reads CLIPBOARD", "regular ✓");
    live.middle_click().unwrap();
    expect(&mut live, "middle click reads PRIMARY", "primary ✓");
    if refused {
        return;
    }

    // A server-side mouse selection is copied to PRIMARY and middle click pastes it back.
    live.drag(0, 0, 7).unwrap();
    let mut selected = None;
    live.pump_until("the selection in PRIMARY", WAIT, |_| {
        read(Primary).is_some_and(|text| text.starts_with("SELECTM"))
    })
    .unwrap();
    selected.get_or_insert(read(Primary).unwrap());
    assert_eq!(read(Regular).as_deref(), Some("regular ✓"));
    live.middle_click().unwrap();
    expect(
        &mut live,
        "middle click pastes the selection",
        &selected.unwrap(),
    );
    assert!(!live.paste_busy());
}
