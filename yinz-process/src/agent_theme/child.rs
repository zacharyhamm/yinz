//! Foreground child supervision shared by the synchronous launchers and the Codex bridge.
use nix::{
    sys::signal::{killpg, raise, Signal},
    unistd::{getpgrp, tcgetpgrp, Pid},
};
use rustix::process::{waitpid, WaitOptions};
use std::os::fd::AsFd;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus};
use std::sync::Arc;
use yinz_runtime::errors::prelude::*;
use yinz_sys::child::{ChildSetup, SharedFd, Step};

pub struct AgentChild {
    child: Child,
    pub(super) theme: Option<super::LaunchGuard>,
    signals: signal_hook::iterator::Signals,
    terminal: Option<SharedFd>,
    foreground: bool,
    paused: bool,
    finished: bool,
}

impl AgentChild {
    pub fn spawn(command: &mut Command) -> Result<Self> {
        use signal_hook::consts::*;
        let watched = [SIGINT, SIGQUIT, SIGTERM, SIGHUP, SIGTSTP, SIGCONT];
        let mut ignored = Vec::new();
        for signal in watched {
            if yinz_sys::signal::is_ignored(signal).context("read inherited signal disposition")? {
                ignored.push(signal);
            }
        }
        let signals =
            signal_hook::iterator::Signals::new(watched).context("watch managed agent signals")?;
        // exec resets caught handlers, but preserves ignored signals. Installing
        // the forwarding handlers must not change the provider's inherited state.
        command.child_setup([Step::IgnoreSignals(ignored)]);
        // The provider gets terminal-generated signals directly. Signals aimed at the
        // launcher are forwarded to this separate group, including its descendants.
        // stdin may be redirected while stdout still belongs to the controlling
        // terminal. Job control must work for that invocation too (eg. TOSTOP).
        let terminal = inherited_terminal().context("retain the launcher's terminal")?;
        let foreground = in_foreground(terminal.as_ref());
        if foreground && let Some(terminal) = &terminal {
            // Hand off before exec: a provider that reads immediately must not stop
            // itself with SIGTTIN. Once spawn returns it is too late even to repeat
            // this, because the provider may have passed the terminal on to a job.
            command.child_setup([Step::Foreground {
                terminal: terminal.clone(),
                required: false,
            }]);
        }
        let child = match command.process_group(0).spawn() {
            Ok(child) => child,
            Err(error) => {
                // The failed child may already have taken the terminal.
                // Reclaim it before the lifecycle guard writes its end.
                if foreground {
                    set_foreground(terminal.as_ref(), getpgrp());
                }
                return Err(error).context("launch managed agent");
            },
        };
        Ok(Self {
            child,
            signals,
            terminal,
            foreground,
            paused: false,
            finished: false,
            theme: None,
        })
    }

    fn set_foreground(&self, group: Pid) {
        set_foreground(self.terminal.as_ref(), group);
    }

    /// The child leads its own process group.
    fn group(&self) -> Pid {
        Pid::from_raw(self.child.id() as i32)
    }

    /// Signals the group. It may be gone already, which the next wait reports.
    fn signal_group(&self, signal: Signal) {
        let _ = killpg(self.group(), signal);
    }

    fn resume_if_foreground(&mut self) {
        if self.paused && in_foreground(self.terminal.as_ref()) {
            self.paused = false;
            self.foreground = true;
            if let Some(theme) = &self.theme {
                theme.mark_job_control(false);
            }
            self.set_foreground(self.group());
        }
    }

    pub fn poll(&mut self) -> Result<Option<ExitStatus>> {
        // A running background job can be foregrounded without another SIGCONT.
        self.resume_if_foreground();
        for signal in self.signals.pending() {
            self.signal_group(Signal::try_from(signal).context("forward a signal")?);
        }
        let pid = rustix::process::Pid::from_child(&self.child);
        match waitpid(Some(pid), WaitOptions::NOHANG | WaitOptions::UNTRACED) {
            Err(rustix::io::Errno::INTR) | Ok(None) => {},
            Err(error) => return Err(error).context("wait for managed agent"),
            Ok(Some((_, status))) if status.stopped() => {
                if self.foreground {
                    self.set_foreground(getpgrp());
                }
                if !self.paused
                    && let Some(theme) = &self.theme
                {
                    theme.mark_job_control(true);
                }
                self.foreground = false;
                self.paused = true;
                // Expose the stop to the shell or pane supervisor. After `fg`/resume,
                // restore the provider's foreground group before waking it.
                raise(Signal::SIGSTOP).context("stop with the managed agent")?;
                self.resume_if_foreground();
                self.signal_group(Signal::SIGCONT);
            },
            Ok(Some((_, status))) => {
                self.finished = true;
                return Ok(Some(ExitStatus::from_raw(status.as_raw())));
            },
        }
        Ok(None)
    }

    pub fn wait(&mut self) -> Result<ExitStatus> {
        loop {
            if let Some(status) = self.poll()? {
                return Ok(status);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

impl Drop for AgentChild {
    fn drop(&mut self) {
        if !self.finished {
            self.signal_group(Signal::SIGKILL);
            self.child.wait().context("reap managed agent").non_fatal();
        }
        if self.foreground {
            self.set_foreground(getpgrp());
        }
    }
}

/// Called after guards have dropped, so signal termination also ends the palette.
pub fn exit_status(status: ExitStatus) -> i32 {
    if let Some(signal) = status.signal() {
        // A signal that cannot be reset or raised leaves the shell's convention for it.
        let _ = yinz_sys::signal::reset(signal);
        let _ = signal_hook::low_level::raise(signal);
        return 128 + signal;
    }
    status.code().unwrap_or(1)
}

/// The first standard stream that is this process's controlling terminal.
fn inherited_terminal() -> std::io::Result<Option<SharedFd>> {
    let (stdin, stdout, stderr) = (std::io::stdin(), std::io::stdout(), std::io::stderr());
    [stdin.as_fd(), stdout.as_fd(), stderr.as_fd()]
        .into_iter()
        .find(|stream| tcgetpgrp(stream).is_ok())
        .map(|stream| stream.try_clone_to_owned().map(Arc::new))
        .transpose()
}

fn in_foreground(terminal: Option<&SharedFd>) -> bool {
    terminal.is_some_and(|terminal| tcgetpgrp(terminal) == Ok(getpgrp()))
}

/// Best effort: a terminal that has hung up has no foreground group to set.
fn set_foreground(terminal: Option<&SharedFd>, group: Pid) {
    // A group outside this PID namespace has no number here.
    if let Some(terminal) = terminal
        && let Some(group) = rustix::process::Pid::from_raw(group.as_raw())
    {
        let _ = yinz_sys::terminal::set_foreground(terminal, group);
    }
}
