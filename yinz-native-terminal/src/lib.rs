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
    #[cfg(target_os = "linux")]
    pub(crate) mod clipboard_context;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) mod clipboard_helper;
    #[cfg(target_os = "linux")]
    pub(crate) mod clipboard_publisher;
    pub mod composer;
    pub mod composition;
    pub mod keyboard;
    pub mod links;
    pub mod prediction;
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
pub use remote::{
    run_remote, Ended, Prepare, PreparePicked, Reattach, RemoteExit, RemoteHooks, RemoteSettings,
    RemoteUpdates,
};
pub use window::run_session_picker;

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
    hooks: Option<RemoteHooks>,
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
        window::run(paths, args, opts, None, hooks, host, validation)
    }
}

/// Open the CLI's graphical window on a local session. The launcher's `hooks` end the process for
/// a signal and let the window reach sessions on SSH hosts.
pub fn run_graphical_cli(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    hooks: RemoteHooks,
) -> anyhow::Result<()> {
    graphical_cli(paths, args, opts, hooks, Host::Embedding)
}

/// [`run_graphical_cli`] for an executable that provides the Yinz update helper.
pub fn run_graphical_cli_with_updates(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    hooks: RemoteHooks,
) -> anyhow::Result<()> {
    graphical_cli(paths, args, opts, hooks, Host::YinzCli)
}

fn graphical_cli(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    hooks: RemoteHooks,
    host: Host,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !args.headless && opts.remote.is_none(),
        "expected a local graphical window"
    );
    run_local(paths, args, opts, Some(hooks), host)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub const CLIPBOARD_READER_ARG: &str = input::clipboard_helper::ARG;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use input::clipboard_helper::{parse_reader_args, ReaderArgs};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn clipboard_reader_main(args: ReaderArgs) -> anyhow::Result<()> {
    input::clipboard_helper::run(args)
}

#[cfg(target_os = "linux")]
pub const CLIPBOARD_PUBLISHER_ARG: &str = input::clipboard_publisher::ARG;

/// The opt-in Linux clipboard publisher process, controlled through its stdin socket.
#[cfg(target_os = "linux")]
pub fn clipboard_publisher_main() -> anyhow::Result<()> {
    input::clipboard_publisher::run()
}

/// Reopen a migrated graphical window from its private native record (#256).
///
/// The record names an attach-only target. This probes that session and connects only to
/// its existing socket: it never spawns, creates or resurrects a session. Until the window
/// presents the record's claim, a failure keeps the record and releases the claim. The
/// failure appears in an error window when stderr is not a terminal, because the
/// reopened process has no terminal of its own. The window gets the launcher's `hooks` and
/// handles signals through them, as a launched one does.
pub fn reopen_native(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    claim: yinz_client::update::resume::NativeClaim,
    hooks: RemoteHooks,
) -> anyhow::Result<i32> {
    use yinz_runtime::errors::prelude::*;
    let state = resume::NativeResume::decode(&claim)?;
    let name = state
        .target
        .name
        .clone()
        .context("native resume record has no session name")?;
    let refuse = |reason: String| -> anyhow::Result<i32> {
        let error = anyhow!(
            "migrated session {:?} {reason}; refusing to create or restore it. The native \
             resume record remains at {}. {}",
            name.as_str(),
            claim.path().display(),
            window::reopen::recorded_guidance(name.as_str(), None)
        );
        window::run(
            paths.clone(),
            yinz_cli::args::TerminalArgs {
                session_name: Some(name.as_str().to_owned()),
                ..Default::default()
            },
            Default::default(),
            None,
            None,
            Host::YinzCli,
            Err(error),
        )?;
        Ok(1)
    };
    match yinz_session::sessions::session_status(&paths, &name) {
        Ok(yinz_ipc::probe::SessionProbe::Alive) => {},
        Ok(yinz_ipc::probe::SessionProbe::Unresponsive) => {
            return refuse("is not responding".into());
        },
        Ok(_) => return refuse("is not available".into()),
        Err(kind) => return refuse(format!("cannot be probed ({kind})")),
    }
    let socket = paths.socket_path(&name)?;
    let stream = match yinz_ipc::consts::ipc_connect(&socket) {
        Ok(stream) => stream,
        Err(error) => return refuse(format!("refused the connection ({error})")),
    };
    let grant = state
        .grant
        .clone()
        .context("native resume record has no grant")?;
    window::reopen::run_resume(
        paths,
        state,
        grant,
        window::reopen::Record::Claim(claim),
        window::reopen::Transport::Local { stream, socket },
        None,
        Some(hooks),
    )
}

/// Admit a verified bound input from the leased entry (#257): reopen the recorded window and
/// present the current attempt's grant to the live session's provisional socket. Nothing
/// here creates or restores a session. Before promotion a refusal falls back to an ordinary
/// participant attachment and leaves the record for a newer attempt; after promotion the
/// record is consumed, and the lease activated, only on the destination's authorized
/// decisions. An invalid state is refused before anything is consumed.
///
/// A record naming a remote target is refused here: only [`admit_native_input_with`], given the
/// launcher's [`RemoteHooks`], reaches a remote host and handles signals.
pub fn admit_native_input(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    input: yinz_client::update::resume::NativeInput,
) -> anyhow::Result<i32> {
    admit(paths, input, Surface::Window, None)
}

/// [`admit_native_input`] for the launcher's successors, local and remote. Signals end them
/// through `hooks.exit`, as they end a launched window, and the window keeps `hooks` to reach SSH
/// hosts. A remote window's successor (#260) prepares an attach-only forward to the recorded host
/// with the recorded remote settings through `hooks.reattach`, inside the successor's budget, and
/// never touches a local session of the same name.
pub fn admit_native_input_with(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    input: yinz_client::update::resume::NativeInput,
    hooks: RemoteHooks,
) -> anyhow::Result<i32> {
    admit(paths, input, Surface::Window, Some(hooks))
}

/// Where an admitted successor runs. The checks, refusals and record handling before it are
/// shared, so a fixture's surface-free successor admits exactly as the window does.
#[derive(Clone, Copy)]
enum Surface {
    /// The production winit window; a refusal opens an error window.
    Window,
    /// The surface-free driver of the real-process fixtures (#428); a refusal is returned.
    #[cfg(feature = "attachment-test-support")]
    Free,
}

fn admit(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    input: yinz_client::update::resume::NativeInput,
    surface: Surface,
    hooks: Option<RemoteHooks>,
) -> anyhow::Result<i32> {
    use yinz_runtime::errors::prelude::*;
    let started = std::time::Instant::now();
    let state = resume::NativeResume::decode_bound(&input)?;
    let binding = input.binding();
    let grant = yinz_types::update_client::NativeGrant {
        revision: yinz_types::update_client::NATIVE_RESUME_REVISION,
        operation: binding.operation.to_string(),
        source_client: binding.source_client,
        claim: input.grant().clone(),
    };
    let name = state
        .target
        .name
        .clone()
        .context("native resume state has no session name")?;
    let host = state.remote.as_ref().map(|remote| remote.host.clone());
    let refuse = |reason: String| -> anyhow::Result<i32> {
        let error = anyhow!(
            "migrated session {:?} {reason}; refusing to create or restore it. The native \
             resume record remains at {} for another attempt. {}",
            name.as_str(),
            input.path().display(),
            window::reopen::recorded_guidance(name.as_str(), host.as_deref())
        );
        match surface {
            Surface::Window => {
                window::run(
                    paths.clone(),
                    yinz_cli::args::TerminalArgs {
                        session_name: Some(name.as_str().to_owned()),
                        ..Default::default()
                    },
                    Default::default(),
                    None,
                    None,
                    Host::YinzCli,
                    Err(error),
                )?;
                Ok(1)
            },
            #[cfg(feature = "attachment-test-support")]
            Surface::Free => Err(error),
        }
    };
    if let Some(remote) = state.remote.clone() {
        let Some(hooks) = hooks else {
            return refuse(format!(
                "is on {}, which this entry cannot reach",
                remote.host
            ));
        };
        return admit_remote(paths, state, grant, input, surface, hooks, remote, started);
    }
    match yinz_session::sessions::session_status(&paths, &name) {
        Ok(yinz_ipc::probe::SessionProbe::Alive) => {},
        Ok(yinz_ipc::probe::SessionProbe::Unresponsive) => {
            return refuse("is not responding".into());
        },
        Ok(_) => return refuse("is not available".into()),
        Err(kind) => return refuse(format!("cannot be probed ({kind})")),
    }
    let socket = paths.socket_path(&name)?;
    let stream = match yinz_ipc::consts::ipc_connect(&socket) {
        Ok(stream) => stream,
        Err(error) => return refuse(format!("refused the connection ({error})")),
    };
    let record = window::reopen::Record::Bound(input);
    let transport = window::reopen::Transport::Local { stream, socket };
    match surface {
        Surface::Window => {
            window::reopen::run_resume(paths, state, grant, record, transport, None, hooks)
        },
        #[cfg(feature = "attachment-test-support")]
        Surface::Free => {
            window::live_restart::run_resume_surface_free(paths, state, grant, record, transport)
        },
    }
}

/// Admit a remote window's successor (#260). Nothing local is probed or connected: the forward
/// to the recorded host is prepared attach-only, within the successor's budget from `started`.
/// A preparation that fails opens the window anyway, in the remote fallback, which keeps the
/// record and reattaches to that host. A signal while preparing cancels it and ends the run.
#[expect(
    clippy::too_many_arguments,
    reason = "one admission's inputs, passed through once"
)]
fn admit_remote(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    state: resume::NativeResume,
    grant: yinz_types::update_client::NativeGrant,
    input: yinz_client::update::resume::NativeInput,
    surface: Surface,
    hooks: RemoteHooks,
    remote: resume::RemoteResumeTarget,
    started: std::time::Instant,
) -> anyhow::Result<i32> {
    use yinz_runtime::errors::prelude::*;
    let name = state
        .target
        .name
        .as_ref()
        .map(|name| name.as_str().to_owned())
        .context("native resume state has no session name")?;
    let attachment = std::sync::Arc::new(remote::Attachment::default());
    let wake = remote::LateWake::default();
    let signals = match surface {
        Surface::Window => Some(
            remote::successor_signals(attachment.clone(), hooks.exit, &wake)
                .context("handle the remote successor's signals")?,
        ),
        #[cfg(feature = "attachment-test-support")]
        Surface::Free => None,
    };
    // The recorded settings, never this image's reading of the configuration.
    let settings = remote::RemoteSettings {
        env: remote.env,
        transport: remote.transport,
        quic_keep_alive_ms: remote.quic_keep_alive_ms,
    };
    let reattach = (hooks.reattach)(&paths, remote.host.clone(), settings.clone());
    let deadline = started + window::reopen::BOUND_ADMIT_LIMIT;
    let admitted = reattach(&name, &attachment.cancelled, deadline)
        .and_then(|prepared| {
            let stream = prepared
                .connect()
                .context("connect through the forward to the recorded host")?;
            Ok((prepared, stream))
        })
        .with_context(|| format!("reattach to {} / {name}", remote.host));
    if let Err(error) = &admitted {
        log::warn!("the remote successor could not prepare its admission forward: {error:#}");
    }
    if !attachment.attach() {
        drop(admitted);
        input.relinquish();
        return Ok(attachment
            .cancelled_status()
            .unwrap_or(yinz_client::INTERRUPTED_EXIT_STATUS));
    }
    let transport = window::reopen::Transport::Remote(window::reopen::RemoteAdmission {
        host: remote.host,
        admitted,
        started,
        reattach,
        settings,
    });
    let record = window::reopen::Record::Bound(input);
    let ran = match surface {
        Surface::Window => window::reopen::run_resume(
            paths,
            state,
            grant,
            record,
            transport,
            Some((attachment, wake)),
            Some(hooks),
        ),
        #[cfg(feature = "attachment-test-support")]
        Surface::Free => {
            window::live_restart::run_resume_surface_free(paths, state, grant, record, transport)
        },
    };
    drop(signals);
    ran
}

pub mod host_reply;

/// Attach over an established Yinz forward. The transport owner supplies the stream and its origin.
///
/// A graphical window without a duration limit adds `host` to the user's remembered SSH hosts
/// once it shows the session, if `host` is a valid SSH destination. Pass `None` to opt out.
pub fn run_forwarded(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    stream: interprocess::local_socket::Stream,
    host: Option<String>,
    name: String,
    focus: &yinz_types::data::SessionConnection,
) -> anyhow::Result<()> {
    run_on_forward(paths, args, opts, stream, (host, None), name, focus)
}

fn run_on_forward(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    args: yinz_cli::args::TerminalArgs,
    opts: yinz_cli::args::CliArgs,
    stream: interprocess::local_socket::Stream,
    (host, over_quic): (Option<String>, Option<bool>),
    name: String,
    focus: &yinz_types::data::SessionConnection,
) -> anyhow::Result<()> {
    // Without a way to replace the forward, a timed-out write could only end the attachment,
    // so the transport owner's forward keeps unbounded writes.
    let connection = session::forwarded(
        stream,
        host,
        over_quic,
        name,
        &args,
        focus,
        args.opening_size(),
        session::Limits::default(),
        // An embedder's forward never takes part in updates.
        session::Participation::Declined,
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
        run_on_forward(
            paths,
            args,
            opts,
            stream,
            (Some(prepared.host().to_owned()), Some(prepared.over_quic())),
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
/// The production window as a surface-free native update participant (#257), the
/// surface-free production successor, and the successor's test-only ordering points (#428).
#[cfg(feature = "attachment-test-support")]
pub mod restart_fixture {
    pub use crate::window::live_restart::{
        run_desktop_source, Launch, NativeParticipant, SourceOptions,
    };
    pub use crate::window::successor::hooks::{
        arm_consume_gate, open_consume_gate, queue_input, set_hold, set_observer, HoldPoint, Input,
        Observed,
    };
    pub use winit::keyboard::NamedKey;

    /// Admit a verified bound input exactly as [`crate::admit_native_input`] does, then run
    /// the production successor without a surface: reopen, provisional attachment, promotion,
    /// and Consume/Activate gated on the destination's decisions. A refusal before the window
    /// would open is returned instead of shown.
    pub fn admit_surface_free(
        paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
        input: yinz_client::update::resume::NativeInput,
    ) -> anyhow::Result<i32> {
        crate::admit(paths, input, crate::Surface::Free, None)
    }

    /// [`admit_surface_free`] for a remote window's successor (#260): as
    /// [`crate::admit_native_input_with`] admits it, without a surface or signal handling.
    pub fn admit_surface_free_with(
        paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
        input: yinz_client::update::resume::NativeInput,
        hooks: crate::RemoteHooks,
    ) -> anyhow::Result<i32> {
        crate::admit(paths, input, crate::Surface::Free, Some(hooks))
    }
}

/// Independent clients, raw publisher drivers and the surface-free window driver for the
/// private graphical clipboard publisher fixtures.
#[cfg(all(target_os = "linux", feature = "attachment-test-support"))]
pub mod clipboard_fixture {
    pub use crate::input::clipboard::ClipboardTarget;
    pub use crate::input::clipboard_publisher::fixture_clients::*;
    pub use crate::window::live_clipboard::LiveClipboard;
}

#[cfg(feature = "attachment-test-support")]
pub use window::local_entry_test::{exercise_cli_window_entry, exercise_cli_window_hooks};
