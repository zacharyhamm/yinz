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

mod session;
mod window;
/// Open a native window, or a headless connection, with the process's resolved `paths`.
pub fn run(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        opts.remote.is_none(),
        "native terminal windows currently support local sessions; omit --remote"
    );
    if args.headless {
        let connection = session::connect(&paths, &args, &opts, args.opening_size())?;
        session::headless(connection, &args)
    } else {
        window::run(paths, args, opts, None)
    }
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
    let connection = session::forwarded(stream, host, name, &args, focus);
    if args.headless {
        session::headless(connection?, &args)
    } else {
        // A failed open reaches the same startup error surface as a local connection.
        window::run(paths, args, opts, Some(connection))
    }
}

#[cfg(feature = "attachment-test-support")]
pub use window::live_window::exercise_live_switch;
