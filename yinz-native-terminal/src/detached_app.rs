//! The process of an app that runs outside any pane (#1664). `window/detached_apps.rs` starts it.
use std::{
    ffi::OsString,
    fs::File,
    os::fd::{AsFd, OwnedFd},
    path::Path,
};
use yinz_runtime::{errors::prelude::*, RuntimePaths};

/// The internal first argument of such a process.
pub const DETACHED_APP_ARG: &str = "--detached-app";

/// Run an app for the window that started this process, and return the app's exit status. The
/// arguments are those after [`DETACHED_APP_ARG`]. Call this before the process has a thread or a
/// descriptor of its own: it goes on in a fork, and closes all but the standard descriptors.
#[expect(
    unsafe_code,
    reason = "only the process entry point can know that nothing owns the descriptors it closes"
)]
pub fn detached_app_main(args: &[OsString]) -> Result<i32> {
    let [sockets, command, args @ ..] = args else {
        bail!("{DETACHED_APP_ARG} is internal: only a window starts an app with it");
    };
    // The libraries of a window leave some descriptors open. With its connection to the desktop,
    // the desktop would not notice that the window is gone.
    // SAFETY: this process has opened none of them, and uses none of them.
    unsafe { close_fds::close_open_fds(3, &[]) };
    detach()?;
    let window = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .context("take the connection to the window")?;
    let paths = RuntimePaths::from_process()?;
    yinz_runtime::logging::configure_logger(&paths)?;
    run(&paths, sockets.as_ref(), command, args, window)
        // Nobody reads stderr once the app runs.
        .inspect_err(|error| log::error!("an app outside any pane failed: {error:#}"))
}

/// Leave the session and the process tree of the window, as a pane's supervisor leaves the
/// session of its server. A window that was updated in place does not know the children that it
/// had before, so the system has to reap this process.
#[expect(unsafe_code, reason = "no safe crate lets a process go on in a fork")]
fn detach() -> Result<()> {
    nix::unistd::setsid().context("leave the window's session")?;
    // SAFETY: there is only this thread, so the child can go on with everything.
    match unsafe { nix::unistd::fork() }.context("leave the window's process tree")? {
        // This runs nothing that the child still needs.
        nix::unistd::ForkResult::Parent { .. } => yinz_sys::process::exit_immediately(0),
        nix::unistd::ForkResult::Child => Ok(()),
    }
}

fn run(
    paths: &RuntimePaths,
    sockets: &Path,
    command: &OsString,
    args: &[OsString],
    window: OwnedFd,
) -> Result<i32> {
    let launch = yinz_display::Detached {
        command,
        args,
        keymaps: paths.keymap_dir(),
        sockets,
        desktop: desktop()?,
    };
    yinz_display::run_detached(launch, window, release_output)
}

/// A connection to the desktop that the window is on, for which winit looks in the same order. A
/// process can go on after a logout, but this connection ends then. None for a window without a
/// desktop, as in tests.
fn desktop() -> Result<Option<OwnedFd>> {
    let has = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let descriptor = if has("WAYLAND_DISPLAY") {
        wayland_client::Connection::connect_to_env()
            .context("connect to the Wayland desktop")?
            .backend()
            .poll_fd()
            .try_clone_to_owned()
    } else if has("DISPLAY") {
        // An X server drops a connection that never says who it is.
        let (connection, _) = x11rb::connect(None).context("connect to the X11 desktop")?;
        connection.stream().as_fd().try_clone_to_owned()
    } else {
        return Ok(None);
    };
    descriptor.context("watch the desktop").map(Some)
}

/// Let go of the connection that came as standard input, and of the window's pipe for errors.
fn release_output() -> Result<()> {
    let null = File::options()
        .read(true)
        .write(true)
        .open("/dev/null")
        .context("open /dev/null")?;
    nix::unistd::dup2_stdin(&null).context("release the standard input")?;
    nix::unistd::dup2_stdout(&null).context("release the standard output")?;
    nix::unistd::dup2_stderr(&null).context("release the standard error")
}
