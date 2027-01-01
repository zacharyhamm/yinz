//! The app's process: its group, its output and its exit status.
use anyhow::Context;
use smithay::reexports::rustix::{
    io::{ioctl_fionbio, Errno},
    process::{
        getpid, getppid, kill_process_group, pidfd_open, set_parent_process_death_signal, Pid,
        PidfdFlags, Signal,
    },
};
use std::{
    ffi::{OsStr, OsString},
    io::{PipeReader, Read},
    os::{
        fd::OwnedFd,
        unix::process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
};

/// How much output to log at once, so that a noisy app cannot hold up its own display. This is
/// what a pipe holds, so one read after the app's exit also finds everything that it wrote.
const OUTPUT_BATCH: u64 = 64 * 1024;
/// A longer line is logged in parts.
const LINE_LIMIT: usize = 8 * 1024;

pub(crate) struct App {
    name: String,
    child: Child,
    /// The app leads this process group. The number stays its own until `finish` reaps the app.
    group: Pid,
    finished: bool,
    output: PipeReader,
    line: Vec<u8>,
}

impl App {
    /// Start the app on the display that listens on `socket`. The program is found as a shell
    /// finds it. A `tied` app is killed when the calling thread ends, even if that is killed.
    pub(crate) fn start(
        program: &OsStr,
        args: &[OsString],
        socket: &Path,
        tied: bool,
    ) -> anyhow::Result<Self> {
        let name = display_name(program);
        let (output, writer) = std::io::pipe().context("create a pipe for the app's output")?;
        ioctl_fionbio(&output, true).context("read the app's output without waiting")?;
        let mut command = Command::new(program);
        command
            .args(args)
            .env("WAYLAND_DISPLAY", socket)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            // The session that Yinz runs in can be a console, SSH or X11. Qt 5 uses Wayland only
            // if this says so.
            .env("XDG_SESSION_TYPE", "wayland")
            // Qt 6 and a desktop's own settings can still choose X11.
            .env("QT_QPA_PLATFORM", "wayland")
            .stdin(Stdio::null())
            .stdout(writer.try_clone().context("share the app's output pipe")?)
            .stderr(writer)
            // A closing pane signals the group of its command. The app must outlive that signal
            // to be asked to close.
            .process_group(0);
        if tied {
            let display = getpid();
            let tie = move || {
                set_parent_process_death_signal(Some(Signal::KILL))?;
                // The display can have ended before that.
                if getppid() == Some(display) {
                    Ok(())
                } else {
                    Err(Errno::SRCH.into())
                }
            };
            // SAFETY: both are single system calls, which are allowed between fork and exec.
            unsafe { command.pre_exec(tie) };
        }
        let child = command
            .spawn()
            .with_context(|| format!("could not start {name}"))?;
        let group = Pid::from_child(&child);
        log::info!("{name} started as process {group}");
        Ok(Self {
            name,
            child,
            group,
            finished: false,
            output,
            line: Vec::new(),
        })
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// A descriptor that becomes readable when the app exits.
    pub(crate) fn exit_watch(&self) -> anyhow::Result<OwnedFd> {
        pidfd_open(self.group, PidfdFlags::empty()).context("watch for the app's exit")
    }

    /// The pipe with the app's output. Call `log_output` when it is readable.
    pub(crate) fn output_watch(&self) -> anyhow::Result<PipeReader> {
        self.output.try_clone().context("watch the app's output")
    }

    pub(crate) fn signal(&self, signal: Signal) {
        if self.finished {
            return;
        }
        // An empty group is not an error: its processes can exit at any time.
        if let Err(error) = kill_process_group(self.group, signal)
            && error != Errno::SRCH
        {
            log::warn!("could not send {signal:?} to {}: {error}", self.name);
        }
    }

    /// Kill what the app left in its process group, and reap the app. Its display is gone, so
    /// nothing in the group can go on.
    pub(crate) fn finish(&mut self) -> anyhow::Result<ExitStatus> {
        self.signal(Signal::KILL);
        let status = self.child.wait().context("wait for the app")?;
        self.finished = true;
        self.log_output();
        self.log_line();
        log::info!("{} ended: {status}", self.name);
        Ok(status)
    }

    /// Log what the app has written. Returns whether it can write more.
    pub(crate) fn log_output(&mut self) -> bool {
        let mut bytes = Vec::new();
        let open = match (&self.output).take(OUTPUT_BATCH).read_to_end(&mut bytes) {
            Ok(read) => read as u64 == OUTPUT_BATCH,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => true,
            Err(error) => {
                log::warn!("could not read the output of {}: {error}", self.name);
                false
            },
        };
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            for part in part.chunks(LINE_LIMIT) {
                self.line.extend_from_slice(part);
                if part.ends_with(b"\n") || self.line.len() >= LINE_LIMIT {
                    self.log_line();
                }
            }
        }
        open
    }

    fn log_line(&mut self) {
        let line = printable(&String::from_utf8_lossy(&self.line));
        let line = line.trim_end();
        if !line.is_empty() {
            log::info!("{}: {line}", self.name);
        }
        self.line.clear();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if !self.finished
            && let Err(error) = self.finish()
        {
            log::warn!("could not end {}: {error:#}", self.name);
        }
    }
}

/// The status that a shell reports for the app.
pub(crate) fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or_default())
}

/// What the pane shows: the program without its directory.
pub(crate) fn display_name(command: &OsStr) -> String {
    let name = Path::new(command).file_name().unwrap_or(command);
    printable(&name.to_string_lossy())
}

/// Text from outside Yinz, without control characters that a terminal would act on.
fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
