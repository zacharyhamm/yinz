//! Kernel operations shared by supervised and in-process panes.

use nix::{
    errno::Errno,
    pty::{OpenptyResult, Winsize},
    sys::{signal::Signal, termios::Termios},
};
use std::{
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::Command,
    sync::Arc,
};
use yinz_runtime::errors::prelude::*;
use yinz_sys::child::{ChildSetup, Step};
use yinz_types::internal_ids::ProcessId;

pub fn open(size: Option<&Winsize>, termios: Option<&Termios>) -> Result<OpenptyResult> {
    let pty = nix::pty::openpty(size, termios).context("failed to open pty")?;
    // An inherited slave would suppress EOF after the pane's own child exits.
    super::fdpass::set_cloexec(&pty.master).context("failed to protect pty master")?;
    super::fdpass::set_cloexec(&pty.slave).context("failed to protect pty slave")?;
    Ok(pty)
}

pub fn resize(terminal: impl AsFd, size: &Winsize) -> nix::Result<()> {
    rustix::termios::tcsetwinsize(
        terminal,
        rustix::termios::Winsize {
            ws_row: size.ws_row,
            ws_col: size.ws_col,
            ws_xpixel: size.ws_xpixel,
            ws_ypixel: size.ws_ypixel,
        },
    )
    .map_err(|error| Errno::from_raw(error.raw_os_error()))
}

/// Attach the child of `command` to the pane terminal and prevent unrelated descriptors from
/// surviving exec. Job control requires this process to have acquired the terminal in its own
/// session.
///
/// The command holds the terminal open until it is dropped.
pub fn attach(command: &mut Command, slave: &OwnedFd, job_control: bool) -> io::Result<()> {
    let slave = Arc::new(slave.try_clone()?);
    if job_control {
        command.process_group(0).child_setup([
            Step::Foreground {
                terminal: slave.clone(),
                required: true,
            },
            // The supervisor ignores these, and an ignored signal stays ignored across exec.
            Step::ResetSignals(vec![libc::SIGTSTP, libc::SIGTTIN, libc::SIGTTOU]),
        ]);
    } else {
        // Here those signals stay ignored. An agent launcher puts its agent in another group,
        // which `^Z` could stop, and nothing can wake a pane without job control.
        command.child_setup([Step::NewSession, Step::ControllingTerminal(slave.clone())]);
    }
    // Keep std's exec-error pipe usable until exec succeeds.
    command.child_setup([Step::Stdio(slave), Step::CloseOnExecFrom(3)]);
    Ok(())
}

/// Signal a pane group, falling back to its leader if it has no separate group.
pub fn signal_group_or_leader(child_pid: ProcessId, signal: Signal) -> Result<()> {
    let pid = super::process_pid(child_pid).context("resolve the pane process to signal")?;
    let group = super::process_group(pid).context("resolve the pane process group to signal")?;
    let group_error = match nix::sys::signal::kill(group, Some(signal)) {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    let error = match nix::sys::signal::kill(pid, Some(signal)) {
        Ok(()) => return Ok(()),
        // The child may exit between its status report and the user's action.
        Err(Errno::ESRCH) if group_error == Errno::ESRCH => return Ok(()),
        // A gone leader does not excuse a surviving group that refused the signal.
        Err(Errno::ESRCH) => group_error,
        Err(error) => error,
    };
    Err(error).with_context(|| format!("failed to send {signal} to pane {pid}"))
}

#[cfg(test)]
#[path = "../unit/pty_host_terminal_tests.rs"]
mod tests;
