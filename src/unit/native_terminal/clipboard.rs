//! Copy and paste through in-process providers on private Linux desktops.
use super::desktop_fixture::{bounded_output, x11_read, Desktop};
use super::*;
use yinz_native_terminal::clipboard_fixture::{
    self as fx,
    ClipboardTarget::{self, Primary, Regular},
    FixtureBinding,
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

/// Read a Wayland selection as an independent client.
fn wl_paste(runtime: &Path, socket_name: &str, primary: bool) -> Option<String> {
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

fn x11_text(display: &str, target: ClipboardTarget) -> Option<String> {
    x11_read(display, target, WAIT).unwrap()
}

// Real windows: the production window, its backend choice and its binding.

#[derive(Debug, serde::Deserialize)]
struct BindingObservation {
    context: serde_json::Value,
    refused: Option<String>,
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
    /// A real window whose pane repeatedly writes `text` with OSC 52 `c`.
    fn open(env: &[(&str, &OsStr)], extra: &str, text: &str) -> Self {
        let fixture = NativeFixture::new();
        fs::write(
            &fixture.config,
            format!(
                "detachable_panes false\nload_plugins clear-defaults=true\npane_frames false\n\
                 {extra}\nterminal {{ initial_columns 80; \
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

// The window binds through its own connection, not unrelated environment.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_real_window_binds_its_own_connection() {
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
        text,
    );
    assert_eq!(window.backend(), "wayland");
    let context = &window.binding.context;
    assert_eq!(window.binding.refused, None, "{context}");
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

// copy_clipboard primary re-routes a pane's OSC 52 `c` to PRIMARY.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_real_window_copy_clipboard_primary() {
    let desktop = Desktop::sway("primary");
    let text = "routed to primary ✓";
    let mut window = RealWindow::open(
        &[
            ("WAYLAND_DISPLAY", OsStr::new(&desktop.socket_name)),
            ("XDG_RUNTIME_DIR", desktop.runtime.as_os_str()),
        ],
        "copy_clipboard \"primary\"",
        text,
    );
    window.wait_served("the PRIMARY copy", || desktop.paste(true), text);
    assert_eq!(desktop.paste(false), None, "CLIPBOARD unchanged");
    window.close();
}

// Verify PRIMARY routing on X11 too.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_real_window_default_path_writes_primary() {
    let mut desktop = Desktop::sway("arboard");
    let display = desktop.start_xwayland();
    let text = "arboard primary ✓";
    let mut window = RealWindow::open(
        &[("DISPLAY", OsStr::new(&display))],
        "copy_clipboard \"primary\"",
        text,
    );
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
         copy_clipboard \"primary\"\nterminal { system_fonts false; }\n",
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
            "clipboard::clipboard_fixture_helper_window_driver",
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
    // arboard opens its own connection from the environment.
    for key in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "WAYLAND_SOCKET",
        "XDG_RUNTIME_DIR",
    ] {
        driver.env_remove(key);
    }
    match binding.split(' ').collect::<Vec<_>>().as_slice() {
        ["refused" | "x11", display] => {
            driver.env("DISPLAY", display);
        },
        ["wayland", runtime, name] => {
            driver
                .env("XDG_RUNTIME_DIR", runtime)
                .env("WAYLAND_DISPLAY", name);
        },
        _ => panic!("unknown driver binding {binding}"),
    }
    let output = GuardedChild::spawn(&mut driver).wait_with_output().unwrap();
    let ran = String::from_utf8_lossy(&output.stdout).contains("1 passed");
    assert_success(output);
    assert!(ran, "the clipboard window driver must run");
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_x11_window_pastes() {
    let mut desktop = Desktop::sway("driver-x11");
    let display = desktop.start_xwayland();
    drive_window(&format!("x11 {display}"));
}

#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_wayland_window_pastes() {
    let desktop = Desktop::sway("driver-wl");
    drive_window(&format!(
        "wayland {} {}",
        desktop.runtime.display(),
        desktop.socket_name
    ));
}

// A refused binding still uses the system clipboard.
#[test]
#[ignore = "needs headless sway, Xwayland and wl-clipboard"]
fn native_clipboard_refused_binding_keeps_the_system_clipboard() {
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
    let mut live = fx::LiveClipboard::open(opts, SESSION, &binding, yinz()).unwrap();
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
        let big = multibyte(MIB);
        live.copy(Regular, &big);
        live.paste_shortcut().unwrap();
        expect(&mut live, "the 1 MiB paste", &big);
        assert_eq!(read(Regular).as_deref(), Some(big.as_str()));
    }

    live.copy(Regular, "regular ✓");
    live.copy(Primary, "primary ✓");
    live.pump_until("independent reads", WAIT, |_| {
        read(Regular).as_deref() == Some("regular ✓")
            && read(Primary).as_deref() == Some("primary ✓")
    })
    .unwrap();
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
