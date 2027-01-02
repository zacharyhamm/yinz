//! Reopened window placement on real outputs: a private headless sway with two outputs
//! for Wayland, and a rootful Xwayland screen, with no window manager, for X11.
//! Run explicitly, since they need sway, swaymsg and Xwayland on PATH:
//! `cargo x test -p yinz-native-terminal --run-ignored only -E 'test(/native_resume_desktop_/)'`
//!
//! Each case runs [`reopen_window_probe`] as a child process, since winit opens one event
//! loop per process. The child builds a record's window state from the outputs it finds,
//! opens the window through the production `reopen_attributes`, presents a frame and
//! reports what winit observes. The parent checks the compositor's or X server's view.
use super::*;
use crate::resume::{Bounds, Monitor, WindowState};
use std::io::{BufRead, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use winit::platform::wayland::EventLoopBuilderExtWayland;
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{ChangeWindowAttributesAux, ConnectionExt, EventMask},
        Event,
    },
    rust_connection::RustConnection,
};

const PROBE: &str = "window::resume_desktop::reopen_window_probe";
const REPORT: &str = "reopen-report ";
const START: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(15);
/// The X11 screen: a single output with no window manager, so requests stand as made.
const X11_SCREEN: [u32; 2] = [1280, 800];
/// The saved size of a normal window and the logical size it must keep.
const NORMAL: [u32; 2] = [640, 400];

// The child.

/// A record's window state for `scenario`, saved on `target` unless the monitor is gone.
fn scenario_state(scenario: &str, target: &Monitor) -> WindowState {
    let at = |dx: i32, dy: i32| Some([target.origin[0] + dx, target.origin[1] + dy]);
    let normal = Bounds {
        inner: NORMAL,
        outer: at(60, 70),
        monitor: Some(target.clone()),
        scale: 1.0,
    };
    let filling = Bounds {
        inner: target.size,
        outer: at(0, 0),
        monitor: Some(target.clone()),
        scale: 1.0,
    };
    match scenario {
        // Saved at scale 2 on an unplugged monitor far to the right, near its bottom edge.
        "removed" => {
            let gone = Monitor {
                name: Some("GONE-1".into()),
                origin: [4000, 0],
                size: [1920, 1080],
            };
            WindowState {
                current: Bounds {
                    inner: [1000, 500],
                    outer: Some([4000 + 1100, 600]),
                    monitor: Some(gone),
                    scale: 2.0,
                },
                normal: None,
                maximized: false,
                fullscreen: false,
            }
        },
        "matched" => WindowState {
            current: Bounds {
                inner: [500, 300],
                outer: at(37, 41),
                ..normal
            },
            normal: None,
            maximized: false,
            fullscreen: false,
        },
        "maximized" | "fullscreen" => WindowState {
            current: filling,
            normal: Some(normal),
            maximized: scenario == "maximized",
            fullscreen: scenario == "fullscreen",
        },
        other => panic!("unknown scenario {other:?}"),
    }
}

struct Opened {
    surface: glutin::surface::Surface<WindowSurface>,
    context: glutin::context::PossiblyCurrentContext,
    window: Arc<Window>,
    planned: serde_json::Value,
    last: Option<serde_json::Value>,
}

struct Probe {
    scenario: String,
    output: Option<String>,
    opened: Option<Opened>,
}

impl Probe {
    #[expect(
        unsafe_code,
        reason = "glutin leaves the validity of a window handle to its caller"
    )]
    fn open(&self, event_loop: &ActiveEventLoop) -> Opened {
        let backend = if winit::platform::x11::ActiveEventLoopExtX11::is_x11(event_loop) {
            WindowBackend::X11
        } else {
            WindowBackend::Wayland
        };
        let available: Vec<_> = event_loop
            .available_monitors()
            .map(|monitor| placement::Available {
                monitor: Monitor::from_handle(monitor.clone()),
                scale: monitor.scale_factor(),
            })
            .collect();
        let target = match &self.output {
            Some(name) => available
                .iter()
                .find(|a| a.monitor.name.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("no output {name:?}")),
            None => available.first().expect("an output"),
        };
        let state = scenario_state(&self.scenario, &target.monitor);
        let attrs = WindowAttributes::default()
            .with_title("Yinz")
            .with_transparent(true);
        let attrs = {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs.with_name("yinz", "Yinz")
        };
        let (attrs, placed, _frame) = reopen_attributes(attrs, &state, event_loop, backend);
        let planned = serde_json::json!({
            "available": available.iter().map(|a| serde_json::json!({
                "name": a.monitor.name,
                "origin": a.monitor.origin,
                "size": a.monitor.size,
                "scale": a.scale,
            })).collect::<Vec<_>>(),
            "monitor": placed.monitor,
            "fallback": placed.fallback,
            "position": placed.position.map(|p| [p.x, p.y]),
            "inner": [placed.inner.width, placed.inner.height],
            "maximized": placed.maximized,
            "fullscreen": placed.fullscreen,
        });
        // The production template, so the probe presents as the terminal does.
        let (window, config) = DisplayBuilder::new()
            .with_window_attributes(Some(attrs))
            .build(
                event_loop,
                ConfigTemplateBuilder::new()
                    .with_alpha_size(8)
                    .with_transparency(requires_transparent_configs(Platform::current())),
                |configs| {
                    let configs: Vec<_> = configs.collect();
                    let best = best_config(
                        configs
                            .iter()
                            .map(|config| (config.supports_transparency(), config.num_samples())),
                    )
                    .expect("an OpenGL configuration");
                    configs.into_iter().nth(best).unwrap()
                },
            )
            .expect("create the reopened window");
        let window = Arc::new(window.expect("a window"));
        let handle = window.window_handle().unwrap();
        let display = config.display();
        let context =
            crate::render::graphics::create_context(&display, &config, handle, Platform::current())
                .unwrap();
        let size = window.inner_size();
        let attrs = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            handle.as_raw(),
            NonZeroU32::new(size.width).unwrap(),
            NonZeroU32::new(size.height).unwrap(),
        );
        // SAFETY: the handle borrows the window. `Opened` takes both and drops the surface first.
        let surface = unsafe { display.create_window_surface(&config, &attrs) }.unwrap();
        let context = context.make_current(&surface).unwrap();
        // A Wayland surface maps only with a buffer attached.
        surface.swap_buffers(&context).unwrap();
        Opened {
            window,
            surface,
            context,
            planned,
            last: None,
        }
    }
}

impl Opened {
    fn report(&mut self) {
        use winit::raw_window_handle::RawWindowHandle;
        let window = &self.window;
        let size = window.inner_size();
        let x11 = match window.window_handle().unwrap().as_raw() {
            RawWindowHandle::Xlib(handle) => Some(handle.window),
            RawWindowHandle::Xcb(handle) => Some(u64::from(handle.window.get())),
            _ => None,
        };
        let fullscreen = match window.fullscreen() {
            Some(Fullscreen::Borderless(monitor)) => {
                serde_json::json!({ "monitor": monitor.and_then(|m| m.name()) })
            },
            Some(Fullscreen::Exclusive(_)) => serde_json::json!("exclusive"),
            None => serde_json::Value::Null,
        };
        let report = serde_json::json!({
            "planned": self.planned,
            "inner": [size.width, size.height],
            "scale": window.scale_factor(),
            "outer_position": window.outer_position().ok().map(|p| [p.x, p.y]),
            "monitor": window.current_monitor().and_then(|m| m.name()),
            "fullscreen": fullscreen,
            "x11": x11,
        });
        if self.last.as_ref() != Some(&report) {
            let mut stdout = std::io::stdout().lock();
            writeln!(stdout, "{REPORT}{report}").unwrap();
            stdout.flush().unwrap();
            self.last = Some(report);
        }
    }
}

impl ApplicationHandler for Probe {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.opened.is_none() {
            let mut opened = self.open(event_loop);
            opened.report();
            self.opened = Some(opened);
        }
    }

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(opened) = self.opened.as_mut() else {
            return;
        };
        if let WindowEvent::Resized(size) = event
            && let (Some(width), Some(height)) =
                (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
        {
            opened.surface.resize(&opened.context, width, height);
            opened.surface.swap_buffers(&opened.context).unwrap();
        }
        opened.report();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // The output a surface entered can change without a window event.
        if let Some(opened) = self.opened.as_mut() {
            opened.report();
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(50),
        ));
    }
}

/// Spawned by the cases below with the desktop and scenario in its environment. Runs
/// until its parent kills it.
#[test]
#[ignore = "a child of the native_resume_desktop_ tests"]
fn reopen_window_probe() {
    let Ok(scenario) = std::env::var("YINZ_TEST_REOPEN_SCENARIO") else {
        return;
    };
    let mut probe = Probe {
        scenario,
        output: std::env::var("YINZ_TEST_REOPEN_OUTPUT").ok(),
        opened: None,
    };
    EventLoop::builder()
        .with_any_thread(true)
        .build()
        .unwrap()
        .run_app(&mut probe)
        .unwrap();
}

// The parent.

fn wait_for<T>(what: &str, timeout: Duration, mut observe: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + timeout;
    loop {
        if let Some(found) = observe() {
            return found;
        }
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Kills its process on drop.
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A running probe and the latest window state it reported.
struct Running {
    reports: mpsc::Receiver<serde_json::Value>,
    latest: Option<serde_json::Value>,
    _child: Owned,
}

impl Running {
    /// The latest report, once one satisfies `ready`.
    fn until(
        &mut self,
        what: &str,
        mut ready: impl FnMut(&serde_json::Value) -> bool,
    ) -> serde_json::Value {
        let end = Instant::now() + SETTLE;
        loop {
            if let Some(latest) = &self.latest
                && ready(latest)
            {
                return latest.clone();
            }
            match self
                .reports
                .recv_timeout(end.saturating_duration_since(Instant::now()))
            {
                Ok(report) => self.latest = Some(report),
                Err(_) => panic!(
                    "timed out waiting for {what}; last report {:?}",
                    self.latest
                ),
            }
        }
    }
}

struct Desktop {
    runtime: tempfile::TempDir,
    wayland: PathBuf,
    ipc: PathBuf,
    display: Option<String>,
    // Dropped in order: Xwayland before its compositor.
    _xwayland: Option<Owned>,
    _sway: Owned,
}

impl Desktop {
    /// A headless sway with `outputs`, and a rootful Xwayland when `x11`.
    fn start(outputs: &str, count: usize, x11: bool) -> Self {
        let runtime = tempfile::Builder::new()
            .prefix("yinz-reopen-")
            .tempdir()
            .unwrap();
        let config = runtime.path().join("sway.cfg");
        // Floating, so sway keeps the sizes clients ask for, including the rootful
        // Xwayland screen's.
        std::fs::write(
            &config,
            format!("xwayland disable\n{outputs}for_window [all] floating enable\n"),
        )
        .unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let sway = Owned(
            Command::new("sway")
                .arg("-c")
                .arg(&config)
                .env_clear()
                .env("PATH", &path)
                .env("HOME", runtime.path())
                .env("XDG_RUNTIME_DIR", runtime.path())
                .env("WLR_BACKENDS", "headless")
                .env("WLR_RENDERER", "pixman")
                .env("WLR_LIBINPUT_NO_DEVICES", "1")
                .env("WLR_HEADLESS_OUTPUTS", count.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start headless sway"),
        );
        let find = |prefix: &str, suffix: &str| {
            std::fs::read_dir(runtime.path())
                .ok()?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .find(|path| {
                    let name = path.file_name().unwrap().to_string_lossy();
                    name.starts_with(prefix) && name.ends_with(suffix) && !name.ends_with(".lock")
                })
        };
        let wayland = wait_for("the sway socket", START, || find("wayland-", ""));
        let ipc = wait_for("the sway IPC socket", START, || find("sway-ipc.", ".sock"));
        let mut desktop = Self {
            wayland,
            ipc,
            display: None,
            _xwayland: None,
            _sway: sway,
            runtime,
        };
        wait_for("sway outputs", START, || {
            (desktop.outputs().len() == count).then_some(())
        });
        if x11 {
            let geometry = format!("{}x{}", X11_SCREEN[0], X11_SCREEN[1]);
            let mut xwayland = Command::new("Xwayland")
                .args(["-displayfd", "1", "-noreset", "-geometry", &geometry])
                .env_clear()
                .env("PATH", &path)
                .env("XDG_RUNTIME_DIR", desktop.runtime.path())
                .env("WAYLAND_DISPLAY", &desktop.wayland)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("start Xwayland");
            let stdout = xwayland.stdout.take().unwrap();
            desktop._xwayland = Some(Owned(xwayland));
            let (found, receive) = mpsc::channel();
            std::thread::spawn(move || {
                for line in std::io::BufReader::new(stdout).lines() {
                    let Ok(line) = line else { return };
                    if let Ok(number) = line.trim().parse::<u32>() {
                        let _ = found.send(format!(":{number}"));
                    }
                }
            });
            desktop.display = Some(receive.recv_timeout(START).expect("Xwayland display"));
        }
        desktop
    }

    fn sway(&self, kind: &str) -> serde_json::Value {
        let output = Command::new("swaymsg")
            .arg("-s")
            .arg(&self.ipc)
            .args(["-r", "-t", kind])
            .stdin(Stdio::null())
            .output()
            .expect("run swaymsg");
        assert!(output.status.success(), "swaymsg -t {kind} failed");
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// Each output's name, logical rectangle and focus.
    fn outputs(&self) -> Vec<(String, [i64; 4], bool)> {
        self.sway("get_outputs")
            .as_array()
            .unwrap()
            .iter()
            .filter(|output| output["active"].as_bool() == Some(true))
            .map(|output| {
                (
                    output["name"].as_str().unwrap().to_owned(),
                    rect(&output["rect"]),
                    output["focused"].as_bool() == Some(true),
                )
            })
            .collect()
    }

    /// The probe's container: its output, rectangle, content size and fullscreen mode.
    fn container(&self) -> Option<(String, [i64; 4], [i64; 2], i64)> {
        fn walk(
            node: &serde_json::Value,
            output: Option<&str>,
        ) -> Option<(String, [i64; 4], [i64; 2], i64)> {
            let output = if node["type"] == "output" {
                node["name"].as_str()
            } else {
                output
            };
            if node["app_id"] == "yinz" {
                let window = rect(&node["window_rect"]);
                return Some((
                    output?.to_owned(),
                    rect(&node["rect"]),
                    [window[2], window[3]],
                    node["fullscreen_mode"].as_i64().unwrap_or(0),
                ));
            }
            ["nodes", "floating_nodes"]
                .iter()
                .filter_map(|key| node[key].as_array())
                .flatten()
                .find_map(|child| walk(child, output))
        }
        walk(&self.sway("get_tree"), None)
    }

    fn probe(&self, scenario: &str, output: Option<&str>, x11: bool) -> Running {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", PROBE, "--include-ignored", "--nocapture"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.runtime.path())
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            // Placement, not rendering, is under test, so no GPU is needed.
            .env("LIBGL_ALWAYS_SOFTWARE", "1")
            .env("RUST_BACKTRACE", "1")
            .env("YINZ_TEST_REOPEN_SCENARIO", scenario)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        if let Some(output) = output {
            child.env("YINZ_TEST_REOPEN_OUTPUT", output);
        }
        if x11 {
            child
                .env("DISPLAY", self.display.as_ref().expect("an X11 display"))
                .env("WINIT_X11_SCALE_FACTOR", "1");
        } else {
            child.env("WAYLAND_DISPLAY", &self.wayland);
        }
        let mut child = child.spawn().expect("start the reopen probe");
        let stdout = child.stdout.take().unwrap();
        let (send, reports) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { return };
                if let Some(report) = line.strip_prefix(REPORT) {
                    let _ = send.send(serde_json::from_str(report).unwrap());
                }
            }
        });
        Running {
            reports,
            latest: None,
            _child: Owned(child),
        }
    }
}

fn rect(value: &serde_json::Value) -> [i64; 4] {
    ["x", "y", "width", "height"].map(|key| value[key].as_i64().unwrap())
}

fn pair(value: &serde_json::Value) -> Option<[i64; 2]> {
    let array = value.as_array()?;
    Some([array.first()?.as_i64()?, array.get(1)?.as_i64()?])
}

/// A planned logical size, which must be whole here.
fn logical(value: &serde_json::Value) -> Option<[f64; 2]> {
    let array = value.as_array()?;
    Some([array.first()?.as_f64()?, array.get(1)?.as_f64()?])
}

fn within(inner: [i64; 4], outer: [i64; 4]) -> bool {
    inner[0] >= outer[0]
        && inner[1] >= outer[1]
        && inner[0] + inner[2] <= outer[0] + outer[2]
        && inner[1] + inner[3] <= outer[1] + outer[3]
}

/// The planned monitor's (name, origin, size) from a report.
fn planned_monitor(report: &serde_json::Value) -> (String, [i64; 2], [i64; 2]) {
    let planned = &report["planned"];
    let index = planned["monitor"].as_u64().expect("a planned monitor") as usize;
    let monitor = &planned["available"][index];
    (
        monitor["name"].as_str().unwrap().to_owned(),
        pair(&monitor["origin"]).unwrap(),
        pair(&monitor["size"]).unwrap(),
    )
}

/// Large enough for the floating rootful Xwayland screen.
const X11_OUTPUT: &str = "output HEADLESS-1 mode 1920x1080 position 0 0\n";
const WAYLAND_OUTPUTS: &str = "output HEADLESS-1 mode 1280x720 position 0 0\n\
                               output HEADLESS-2 mode 800x600 position 1280 0\n";

/// A window saved on an unplugged monitor maps on an available output, wholly inside it,
/// at its saved logical size. Wayland gives no position, so the compositor picks the output.
#[test]
#[ignore = "requires sway"]
fn native_resume_desktop_wayland_removed_monitor_maps_visibly_at_its_logical_size() {
    let desktop = Desktop::start(WAYLAND_OUTPUTS, 2, false);
    let mut probe = desktop.probe("removed", None, false);
    let report = probe.until("a report", |_| true);
    assert_eq!(report["planned"]["fallback"], true, "{report}");
    assert_eq!(report["planned"]["position"], serde_json::Value::Null);
    assert_eq!(logical(&report["planned"]["inner"]), Some([500.0, 250.0]));
    let outputs = desktop.outputs();
    let (output, frame, content, _) = wait_for("the mapped window", SETTLE, || {
        desktop
            .container()
            .filter(|(_, _, content, _)| *content == [500, 250])
    });
    let (_, screen, _) = outputs
        .iter()
        .find(|(name, _, _)| *name == output)
        .unwrap_or_else(|| panic!("mapped on unknown output {output:?}"));
    assert!(
        within(frame, *screen),
        "{frame:?} outside {output} {screen:?}"
    );
    assert_eq!(content, [500, 250]);
    // winit learns the output when the surface enters it.
    let report = probe.until("the entered output", |report| {
        report["monitor"].as_str() == Some(output.as_str())
    });
    let scale = report["scale"].as_f64().unwrap();
    assert_eq!(
        pair(&report["inner"]),
        Some([500, 250].map(|length| (f64::from(length) * scale).round() as i64)),
        "{report}"
    );
}

/// Fullscreen restores on the saved output, here the one sway does not focus, after the
/// window opens at its normal bounds.
#[test]
#[ignore = "requires sway"]
fn native_resume_desktop_wayland_fullscreen_restores_on_the_saved_output() {
    let desktop = Desktop::start(WAYLAND_OUTPUTS, 2, false);
    let (saved, screen, _) = desktop
        .outputs()
        .into_iter()
        .find(|(_, _, focused)| !focused)
        .expect("an unfocused output");
    let mut probe = desktop.probe("fullscreen", Some(&saved), false);
    let report = probe.until("a report", |_| true);
    assert_eq!(report["planned"]["fallback"], false, "{report}");
    assert_eq!(report["planned"]["fullscreen"], true);
    assert_eq!(planned_monitor(&report).0, saved);
    assert_eq!(
        logical(&report["planned"]["inner"]),
        Some(NORMAL.map(f64::from))
    );
    // Sway applies the fullscreen size once the client commits at it.
    let (output, _, _, _) = wait_for("the fullscreen window to cover its output", SETTLE, || {
        desktop
            .container()
            .filter(|(_, frame, _, mode)| *mode == 1 && *frame == screen)
    });
    assert_eq!(output, saved);
}

/// Records the X server's view of top-level windows and `_NET_WM_STATE` requests, which
/// winit sends to the root window for a window manager to act on.
struct RootObserver {
    seen: Arc<Mutex<Vec<Seen>>>,
    atoms: [u32; 4],
}

#[derive(Clone, Debug)]
enum Seen {
    State { window: u32, data: [u32; 5] },
    Configure { window: u32, at: [i64; 2] },
}

impl RootObserver {
    const STATE: usize = 0;
    const HORIZONTAL: usize = 1;
    const VERTICAL: usize = 2;
    const FULLSCREEN: usize = 3;

    fn start(display: &str) -> Self {
        let (connection, screen) = RustConnection::connect(Some(display)).unwrap();
        let root = connection.setup().roots[screen].root;
        connection
            .change_window_attributes(
                root,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::SUBSTRUCTURE_NOTIFY),
            )
            .unwrap()
            .check()
            .unwrap();
        let atoms = [
            "_NET_WM_STATE",
            "_NET_WM_STATE_MAXIMIZED_HORZ",
            "_NET_WM_STATE_MAXIMIZED_VERT",
            "_NET_WM_STATE_FULLSCREEN",
        ]
        .map(|name| {
            connection
                .intern_atom(false, name.as_bytes())
                .unwrap()
                .reply()
                .unwrap()
                .atom
        });
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        std::thread::spawn(move || {
            // Ends when Xwayland exits with the fixture.
            while let Ok(event) = connection.wait_for_event() {
                let seen = match event {
                    Event::ClientMessage(message) if message.type_ == atoms[Self::STATE] => {
                        Seen::State {
                            window: message.window,
                            data: message.data.as_data32(),
                        }
                    },
                    Event::ConfigureNotify(configure) => Seen::Configure {
                        window: configure.window,
                        at: [i64::from(configure.x), i64::from(configure.y)],
                    },
                    _ => continue,
                };
                record.lock().unwrap().push(seen);
            }
        });
        Self { seen, atoms }
    }

    /// Whether `window` asked to add `wanted` to its state.
    fn requested(&self, window: u32, wanted: &[usize]) -> bool {
        self.seen.lock().unwrap().iter().any(|seen| match seen {
            Seen::State { window: from, data } => {
                *from == window
                    && data[0] == 1
                    && wanted
                        .iter()
                        .all(|&atom| data[1..3].contains(&self.atoms[atom]))
            },
            Seen::Configure { .. } => false,
        })
    }

    fn moved_to(&self, window: u32, at: [i64; 2]) -> bool {
        self.seen.lock().unwrap().iter().any(|seen| {
            matches!(seen, Seen::Configure { window: moved, at: to } if *moved == window && *to == at)
        })
    }
}

fn x11_window(report: &serde_json::Value) -> u32 {
    u32::try_from(report["x11"].as_u64().expect("an X11 window")).unwrap()
}

/// A position saved on a monitor that is still present is honored exactly.
#[test]
#[ignore = "requires sway and Xwayland"]
fn native_resume_desktop_x11_honors_a_saved_position() {
    let desktop = Desktop::start(X11_OUTPUT, 1, true);
    let mut probe = desktop.probe("matched", None, true);
    let report = probe.until("the saved position", |report| {
        let (_, origin, _) = planned_monitor(report);
        pair(&report["outer_position"]) == Some([origin[0] + 37, origin[1] + 41])
    });
    assert_eq!(report["planned"]["fallback"], false, "{report}");
    assert_eq!(pair(&report["inner"]), Some([500, 300]));
    assert_eq!(
        report["monitor"].as_str(),
        Some(planned_monitor(&report).0.as_str())
    );
}

/// A window saved on an unplugged monitor keeps its offset on the available one, clamped
/// to stay wholly visible, and keeps its logical size at the new scale.
#[test]
#[ignore = "requires sway and Xwayland"]
fn native_resume_desktop_x11_removed_monitor_falls_back_visibly() {
    let desktop = Desktop::start(X11_OUTPUT, 1, true);
    let mut probe = desktop.probe("removed", None, true);
    let report = probe.until("a mapped window", |report| {
        report["outer_position"] != serde_json::Value::Null && report["monitor"].is_string()
    });
    assert_eq!(report["planned"]["fallback"], true, "{report}");
    let (name, origin, size) = planned_monitor(&report);
    assert_eq!(size, X11_SCREEN.map(i64::from), "{report}");
    // The offset (1100, 600) from the old origin is clamped against the 500x250 window.
    let expected = [origin[0] + 780, origin[1] + 550];
    let report = probe.until("the fallback position", |report| {
        pair(&report["outer_position"]) == Some(expected)
    });
    assert_eq!(pair(&report["inner"]), Some([500, 250]));
    assert!(within(
        [expected[0], expected[1], 500, 250],
        [origin[0], origin[1], size[0], size[1]]
    ));
    assert_eq!(report["monitor"].as_str(), Some(name.as_str()));
}

/// A maximized window opens at its normal bounds, then asks to be maximized.
#[test]
#[ignore = "requires sway and Xwayland"]
fn native_resume_desktop_x11_maximized_opens_at_normal_bounds_then_maximizes() {
    let desktop = Desktop::start(X11_OUTPUT, 1, true);
    let observer = RootObserver::start(desktop.display.as_ref().unwrap());
    let mut probe = desktop.probe("maximized", None, true);
    let report = probe.until("the normal position", |report| {
        let (_, origin, _) = planned_monitor(report);
        pair(&report["outer_position"]) == Some([origin[0] + 60, origin[1] + 70])
    });
    assert_eq!(report["planned"]["maximized"], true, "{report}");
    assert_eq!(pair(&report["inner"]), Some(NORMAL.map(i64::from)));
    let window = x11_window(&report);
    wait_for("the maximize request", SETTLE, || {
        observer
            .requested(window, &[RootObserver::HORIZONTAL, RootObserver::VERTICAL])
            .then_some(())
    });
}

/// A fullscreen window moves to its chosen output's origin and asks for fullscreen there.
#[test]
#[ignore = "requires sway and Xwayland"]
fn native_resume_desktop_x11_fullscreen_requests_the_chosen_output() {
    let desktop = Desktop::start(X11_OUTPUT, 1, true);
    let observer = RootObserver::start(desktop.display.as_ref().unwrap());
    let mut probe = desktop.probe("fullscreen", None, true);
    let report = probe.until("fullscreen on a monitor", |report| {
        report["fullscreen"]["monitor"].is_string()
    });
    let (name, origin, _) = planned_monitor(&report);
    assert_eq!(report["planned"]["fullscreen"], true, "{report}");
    assert_eq!(
        report["fullscreen"]["monitor"].as_str(),
        Some(name.as_str())
    );
    let window = x11_window(&report);
    wait_for("the fullscreen request", SETTLE, || {
        (observer.requested(window, &[RootObserver::FULLSCREEN])
            && observer.moved_to(window, origin))
        .then_some(())
    });
}
