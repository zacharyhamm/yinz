//! Native window client, adapted from the Zellij terminal renderer.
#[macro_use]
mod diagnostics {
    macro_rules! report {
        ($($arg:tt)*) => { log::warn!($($arg)*) };
    }
}
pub mod emulation;
pub mod input {
    pub mod clipboard;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) mod clipboard_helper;
    #[cfg(target_os = "linux")]
    pub(crate) mod clipboard_owner;
    pub mod composition;
    pub mod keyboard;
    pub mod links;
}
pub mod render;
pub mod text;
pub mod platform {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Platform {
        Linux,
        MacOs,
        Windows,
    }
    impl Platform {
        pub const fn current() -> Self {
            if cfg!(target_os = "macos") {
                Self::MacOs
            } else {
                Self::Linux
            }
        }
    }
}
#[cfg(test)]
mod testing {
    pub mod painter;

    /// Paths for a native terminal test: the process's own, which the test harness isolates
    /// through the environment as it does for a spawned client.
    pub fn paths() -> std::sync::Arc<yinz_runtime::RuntimePaths> {
        std::sync::Arc::new(yinz_runtime::RuntimePaths::from_process().expect("resolve test paths"))
    }
}

mod remote;
mod resume;
mod session;
mod window;
pub use remote::{run_remote, Ended, Prepare, Reattach, RemoteExit};

#[derive(Clone, Copy)]
pub(crate) enum Host {
    Embedding,
    YinzCli,
}

/// Open a local viewer using the host application's resolved runtime paths.
pub fn run(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
) -> anyhow::Result<()> {
    // The launcher routes --remote to `run_remote`, which prepares the forward first.
    anyhow::ensure!(
        opts.remote.is_none(),
        "a remote native terminal must be started through run_remote"
    );
    run_local(paths, args, opts, None, Host::Embedding)
}

fn run_local(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    cli_exit: Option<RemoteExit>,
    host: Host,
) -> anyhow::Result<()> {
    let validation = args
        .session_options()
        .map_or(Ok(()), |options| options.validate_native_overrides());
    if args.headless {
        validation?;
        let connection = session::connect(&paths, &args, &opts, args.opening_size())?;
        session::headless(connection, &args)
    } else {
        window::run(paths, args, opts, None, cli_exit, host, validation)
    }
}

/// The local graphical CLI owns process signals through its exit handler.
pub fn run_graphical_cli(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    exit: RemoteExit,
) -> anyhow::Result<()> {
    graphical_cli(paths, args, opts, exit, Host::Embedding)
}

/// Open a graphical CLI window whose executable provides the Yinz update helper.
pub fn run_graphical_cli_with_updates(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    exit: RemoteExit,
) -> anyhow::Result<()> {
    graphical_cli(paths, args, opts, exit, Host::YinzCli)
}

fn graphical_cli(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    exit: RemoteExit,
    host: Host,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !args.headless && opts.remote.is_none(),
        "expected a local graphical window"
    );
    run_local(paths, args, opts, Some(exit), host)
}

/// Decode the private native record before opening a display, or connecting to a server.
pub fn resume_client(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    claim: yinz_client::update::resume::NativeClaim,
    exit: RemoteExit,
) -> anyhow::Result<i32> {
    let state: resume::NativeResume = claim.decode()?;
    state.validate()?;
    state.installation.verify()?;
    let paths = std::sync::Arc::new(
        (*paths)
            .clone()
            .with_data_dir(state.installation.data_dir.clone()),
    );
    window::run_resume(paths, state, claim, exit)?;
    Ok(0)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub const CLIPBOARD_OWNER_ARG: &str = input::clipboard_helper::ARG;

#[cfg(target_os = "linux")]
pub const CLIPBOARD_OWNER_REVISION: u32 = input::clipboard_owner::REVISION;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn clipboard_owner_main(mode: &str) -> anyhow::Result<()> {
    input::clipboard_helper::run(mode)
}

pub mod host_reply;

/// Attach over an established Yinz forward. The transport owner supplies the stream and its origin.
pub fn run_forwarded(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    stream: interprocess::local_socket::Stream,
    host: Option<String>,
    name: String,
    focus: &yinz_types::data::SessionConnection,
) -> anyhow::Result<()> {
    // Without a way to replace the forward, a timed-out write could only end the attachment,
    // so the transport owner's forward keeps unbounded writes.
    let connection = session::forwarded(
        stream,
        host,
        name,
        &args,
        focus,
        args.opening_size(),
        session::Limits::default(),
    );
    if args.headless {
        session::headless(connection?, &args)
    } else {
        // A failed open reaches the same startup error surface as a local connection.
        window::run(
            paths,
            args,
            opts,
            Some(connection),
            None,
            Host::Embedding,
            Ok(()),
        )
    }
}

/// Attach through a prepared remote forward, which lives exactly as long as this attachment:
/// it is released once the headless capture or window ends, whether it succeeded or failed.
pub fn run_prepared(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    prepared: yinz_client::remote_sessions::PreparedRemote,
    focus: &yinz_types::data::SessionConnection,
) -> anyhow::Result<()> {
    let attached = prepared.connect().and_then(|stream| {
        run_forwarded(
            paths,
            args,
            opts,
            stream,
            Some(prepared.host().to_owned()),
            prepared.session().as_str().to_owned(),
            focus,
        )
    });
    drop(prepared);
    attached
}

#[cfg(test)]
#[path = "unit/prepared_tests.rs"]
mod prepared_tests;

#[cfg(test)]
#[path = "unit/remote_tests.rs"]
mod remote_tests;

#[cfg(feature = "attachment-test-support")]
pub use window::live_forward::ForwardedWindow;
#[cfg(feature = "attachment-test-support")]
pub use window::live_window::exercise_live_switch;

#[cfg(any(test, feature = "attachment-test-support"))]
#[path = "unit/local_entry.rs"]
mod local_entry_test;

#[cfg(feature = "attachment-test-support")]
pub use local_entry_test::exercise_cli_window_entry;
