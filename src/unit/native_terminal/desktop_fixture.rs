//! Private headless desktops for the clipboard fixtures: a headless sway in its own
//! 0700 runtime directory, and optionally a rootful Xwayland on it as an independent X server.
//! Every process is killed and reaped when the desktop is dropped.
//!
//! Shared by the `native_terminal` clipboard suites and the `yinz` binary's restart and SSH tests.
use std::{
    fs,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    time::{Duration, Instant},
};

pub(super) struct Desktop {
    pub(super) runtime: PathBuf,
    pub(super) socket_name: String,
    processes: Vec<Child>,
    /// The Xwayland display, once started.
    pub(super) display: Option<String>,
    _directory: tempfile::TempDir,
}

fn wait_for<T>(what: &str, child: &mut Child, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + yinz_test_support::default_timeout();
    loop {
        if let Some(value) = ready() {
            return value;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("{what} exited with {status}");
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::park_timeout(Duration::from_millis(20));
    }
}

impl Desktop {
    /// A headless sway with one seat and data-control, in a short private runtime directory.
    pub(super) fn sway(label: &str) -> Self {
        Self::sway_with_config(label, "")
    }

    pub(super) fn sway_with_config(label: &str, config_lines: &str) -> Self {
        // Unix socket paths are short, so the runtime directory lives directly in /tmp.
        let directory = tempfile::Builder::new()
            .prefix("yc-")
            .tempdir_in("/tmp")
            .unwrap();
        let runtime = directory.path().canonicalize().unwrap();
        fs::set_permissions(
            &runtime,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let config = runtime.join("sway.config");
        fs::write(&config, format!("xwayland disable\n{config_lines}\n")).unwrap();
        let log = fs::File::create(runtime.join(format!("{label}-sway.log"))).unwrap();
        let mut command = Command::new("sway");
        command
            .arg("-c")
            .arg(&config)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &runtime)
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .process_group(0);
        // Owned by the desktop at once, so a failed readiness wait still kills and reaps it.
        let sway = command.spawn().expect("start headless sway");
        let mut desktop = Self {
            runtime: runtime.clone(),
            socket_name: String::new(),
            processes: vec![sway],
            display: None,
            _directory: directory,
        };
        desktop.socket_name = wait_for(
            "the headless sway socket",
            &mut desktop.processes[0],
            || {
                fs::read_dir(&runtime).ok()?.find_map(|entry| {
                    let name = entry.ok()?.file_name().into_string().ok()?;
                    (name.starts_with("wayland-") && !name.ends_with(".lock")).then_some(name)
                })
            },
        );
        // The compositor accepts clients once its socket answers a registry roundtrip.
        let socket = desktop.socket();
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        while std::os::unix::net::UnixStream::connect(&socket).is_err() {
            assert!(
                Instant::now() < deadline,
                "headless sway never accepted clients"
            );
            std::thread::park_timeout(Duration::from_millis(20));
        }
        desktop
    }

    pub(super) fn socket(&self) -> PathBuf {
        self.runtime.join(&self.socket_name)
    }

    /// Start a rootful Xwayland on this compositor; returns its display.
    pub(super) fn start_xwayland(&mut self) -> String {
        self.start_xwayland_with(
            |display| x11rb::connect(Some(display)).is_ok(),
            yinz_test_support::default_timeout(),
        )
    }

    /// [`Self::start_xwayland`] with its readiness probe. Each probe runs on a helper thread
    /// joined against `timeout`, so a server that accepts but never answers cannot stall the
    /// fixture; Xwayland is owned by the desktop from its spawn and reaped on any failure.
    pub(super) fn start_xwayland_with(
        &mut self,
        ready: fn(&str) -> bool,
        timeout: Duration,
    ) -> String {
        let (read, write): (OwnedFd, OwnedFd) = nix::unistd::pipe().unwrap();
        let log = fs::File::create(self.runtime.join("xwayland.log")).unwrap();
        let mut command = Command::new("Xwayland");
        command
            .args(["-displayfd", "3", "-noreset", "-nolisten", "tcp", "-shm"])
            .args(["-geometry", "1024x768"])
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("WAYLAND_DISPLAY", self.socket())
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .process_group(0);
        let fd = write.as_raw_fd();
        // SAFETY: dup2 is async-signal-safe and touches only the forked child.
        unsafe {
            command.pre_exec(move || {
                if nix::libc::dup2(fd, 3) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        self.processes
            .push(command.spawn().expect("start Xwayland"));
        let xwayland = self.processes.len() - 1;
        drop(write);
        let mut pipe = fs::File::from(read);
        let flags = nix::fcntl::fcntl(&pipe, nix::fcntl::FcntlArg::F_GETFL).unwrap();
        nix::fcntl::fcntl(
            &pipe,
            nix::fcntl::FcntlArg::F_SETFL(
                nix::fcntl::OFlag::from_bits_truncate(flags) | nix::fcntl::OFlag::O_NONBLOCK,
            ),
        )
        .unwrap();
        let mut announced = Vec::new();
        let display = wait_for(
            "the Xwayland display number",
            &mut self.processes[xwayland],
            || {
                use std::io::Read;
                let mut chunk = [0u8; 32];
                if let Ok(count) = pipe.read(&mut chunk) {
                    announced.extend_from_slice(&chunk[..count]);
                }
                let text = std::str::from_utf8(&announced).ok()?;
                text.ends_with('\n').then(|| format!(":{}", text.trim()))
            },
        );
        // Ready once an independent client can query the selection owner.
        let deadline = Instant::now() + timeout;
        loop {
            let (sender, answer) = std::sync::mpsc::channel();
            let probe = display.clone();
            std::thread::spawn(move || {
                let _ = sender.send(ready(&probe));
            });
            let remaining = deadline.saturating_duration_since(Instant::now());
            match answer.recv_timeout(remaining) {
                Ok(true) => break,
                Ok(false) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {},
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    panic!("Xwayland's readiness probe stalled past its deadline")
                },
            }
            assert!(Instant::now() < deadline, "Xwayland never accepted clients");
            std::thread::park_timeout(Duration::from_millis(20));
        }
        self.display = Some(display.clone());
        display
    }

    /// A command for an independent Wayland client of this compositor.
    pub(super) fn wayland_client(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .stdin(Stdio::null());
        command
    }

    /// Paste `primary` or the regular selection as an independent client, bounded.
    pub(super) fn paste(&self, primary: bool) -> Option<String> {
        let mut command = self.wayland_client("wl-paste");
        command.args(["-n", "-t", "text/plain;charset=utf-8"]);
        if primary {
            command.arg("-p");
        }
        let output = bounded_output(&mut command, Duration::from_secs(10));
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).unwrap())
    }
}

impl Desktop {
    /// End the desktop, as a logout does.
    pub(super) fn end(&mut self) {
        for mut process in self.processes.drain(..).rev() {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.end();
    }
}

/// Run `command` to completion within `timeout`, killing it otherwise.
pub(super) fn bounded_output(command: &mut Command, timeout: Duration) -> Output {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let read = |mut pipe: Box<dyn std::io::Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            bytes
        })
    };
    let stdout = read(Box::new(stdout));
    let stderr = read(Box::new(stderr));
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            break child.wait().unwrap();
        }
        std::thread::park_timeout(Duration::from_millis(10));
    };
    Output {
        status,
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
    }
}

/// A readiness probe that never answers is abandoned at its deadline, and the Xwayland it was
/// waiting for is killed and reaped with the desktop.
#[test]
#[ignore = "needs headless sway and Xwayland"]
fn native_desktop_fixture_stalled_x11_readiness_is_reaped() {
    let mut desktop = Desktop::sway("stalled-readiness");
    let started = Instant::now();
    let stalled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        desktop.start_xwayland_with(
            |_| {
                std::thread::sleep(Duration::from_secs(60));
                true
            },
            Duration::from_secs(2),
        )
    }));
    assert!(stalled.is_err(), "the stalled probe must fail the fixture");
    assert!(started.elapsed() < Duration::from_secs(30));
    let xwayland = desktop.processes.last().unwrap().id();
    assert!(Path::new(&format!("/proc/{xwayland}")).exists());
    drop(desktop);
    assert!(
        !Path::new(&format!("/proc/{xwayland}")).exists(),
        "Xwayland was killed and reaped with the desktop"
    );
}

use std::os::fd::AsFd;
use x11rb::{
    connection::Connection,
    protocol::{
        xproto::{
            Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, Property, Window,
            WindowClass,
        },
        Event,
    },
    rust_connection::RustConnection,
};
use yinz_native_terminal::input::clipboard::ClipboardTarget;
use yinz_runtime::errors::prelude::*;

struct X11Reader {
    connection: RustConnection,
    window: Window,
    property: Atom,
    incr: Atom,
    utf8: Atom,
    clipboard: Atom,
}

impl X11Reader {
    fn connect(display: &str) -> Result<Self> {
        let (connection, screen) =
            x11rb::connect(Some(display)).context("connect a fixture X11 client")?;
        let root = connection.setup().roots[screen].root;
        let window = connection.generate_id()?;
        connection
            .create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check()?;
        let atom = |name: &[u8]| -> Result<Atom> {
            Ok(connection.intern_atom(false, name)?.reply()?.atom)
        };
        Ok(Self {
            property: atom(b"YINZ_FIXTURE_READ")?,
            incr: atom(b"INCR")?,
            utf8: atom(b"UTF8_STRING")?,
            clipboard: atom(b"CLIPBOARD")?,
            connection,
            window,
        })
    }

    fn selection(&self, target: ClipboardTarget) -> Atom {
        match target {
            ClipboardTarget::Regular => self.clipboard,
            ClipboardTarget::Primary => AtomEnum::PRIMARY.into(),
        }
    }

    fn next_event(&self, deadline: Instant) -> Result<Event> {
        loop {
            if let Some(event) = self.connection.poll_for_event()? {
                return Ok(event);
            }
            anyhow::ensure!(Instant::now() < deadline, "fixture X11 client timed out");
            use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
            let mut fds = [PollFd::new(
                self.connection.stream().as_fd(),
                PollFlags::POLLIN,
            )];
            let timeout = PollTimeout::try_from(deadline.saturating_duration_since(Instant::now()))
                .context("encode fixture X11 timeout")?;
            if let Err(error) = poll(&mut fds, timeout)
                && error != nix::errno::Errno::EINTR
            {
                return Err(error).context("wait for fixture X11 clipboard");
            }
        }
    }

    fn request(&self, target: ClipboardTarget) -> Result<()> {
        self.connection
            .delete_property(self.window, self.property)?;
        self.connection.convert_selection(
            self.window,
            self.selection(target),
            self.utf8,
            self.property,
            x11rb::CURRENT_TIME,
        )?;
        self.connection.flush()?;
        Ok(())
    }

    fn take_property(&self) -> Result<x11rb::protocol::xproto::GetPropertyReply> {
        Ok(self
            .connection
            .get_property(
                true,
                self.window,
                self.property,
                AtomEnum::ANY,
                0,
                u32::MAX / 4,
            )?
            .reply()?)
    }

    fn read(&self, target: ClipboardTarget, timeout: Duration) -> Result<Option<String>> {
        let deadline = Instant::now() + timeout;
        self.request(target)?;
        let notify = loop {
            if let Event::SelectionNotify(event) = self.next_event(deadline)?
                && event.requestor == self.window
            {
                break event;
            }
        };
        if notify.property == x11rb::NONE {
            return Ok(None);
        }
        let first = self.take_property()?;
        if first.type_ != self.incr {
            return Ok(Some(
                String::from_utf8(first.value).context("fixture read UTF-8")?,
            ));
        }
        let mut bytes = Vec::new();
        loop {
            match self.next_event(deadline)? {
                Event::PropertyNotify(event)
                    if event.window == self.window
                        && event.atom == self.property
                        && event.state == Property::NEW_VALUE =>
                {
                    let chunk = self.take_property()?;
                    if chunk.value.is_empty() {
                        break;
                    }
                    bytes.extend_from_slice(&chunk.value);
                },
                _ => {},
            }
        }
        Ok(Some(
            String::from_utf8(bytes).context("fixture INCR read UTF-8")?,
        ))
    }
}

/// Read `target` on `display` as an independent client.
pub(super) fn x11_read(
    display: &str,
    target: ClipboardTarget,
    timeout: Duration,
) -> Result<Option<String>> {
    X11Reader::connect(display)?.read(target, timeout)
}
