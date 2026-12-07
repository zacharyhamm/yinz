//! Private headless desktops for the clipboard publisher fixtures: a headless sway in its own
//! 0700 runtime directory, and optionally a rootful Xwayland on it as an independent X server.
//! Every process is killed and reaped when the desktop is dropped.
use super::*;
use std::os::fd::{AsRawFd, OwnedFd};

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
        fs::write(&config, "xwayland disable\n").unwrap();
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
        let mut sway = command.spawn().expect("start headless sway");
        let socket_name = wait_for("the headless sway socket", &mut sway, || {
            fs::read_dir(&runtime).ok()?.find_map(|entry| {
                let name = entry.ok()?.file_name().into_string().ok()?;
                (name.starts_with("wayland-") && !name.ends_with(".lock")).then_some(name)
            })
        });
        let desktop = Self {
            runtime,
            socket_name,
            processes: vec![sway],
            display: None,
            _directory: directory,
        };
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
        let mut xwayland = command.spawn().expect("start Xwayland");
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
        let display = wait_for("the Xwayland display number", &mut xwayland, || {
            use std::io::Read;
            let mut chunk = [0u8; 32];
            if let Ok(count) = pipe.read(&mut chunk) {
                announced.extend_from_slice(&chunk[..count]);
            }
            let text = std::str::from_utf8(&announced).ok()?;
            text.ends_with('\n').then(|| format!(":{}", text.trim()))
        });
        self.processes.push(xwayland);
        // Ready once an independent client can query the selection owner.
        let deadline = Instant::now() + yinz_test_support::default_timeout();
        while yinz_native_terminal::clipboard_fixture::x11_owner(
            &display,
            yinz_native_terminal::clipboard_fixture::ClipboardTarget::Regular,
        )
        .is_err()
        {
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

    /// An independent owner of `primary` or the regular selection holding `text`, until killed.
    pub(super) fn competing_copy(&self, primary: bool, text: &str) -> GuardedChild {
        let mut command = self.wayland_client("wl-copy");
        command.arg("--foreground");
        if primary {
            command.arg("-p");
        }
        command
            .arg(text)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        GuardedChild::spawn(&mut command)
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        for process in self.processes.iter_mut().rev() {
            let _ = process.kill();
            let _ = process.wait();
        }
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
