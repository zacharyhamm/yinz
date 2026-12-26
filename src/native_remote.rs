//! `yinz terminal --remote HOST [SESSION] [--create]`: a native window over a forward this
//! process prepares through OpenSSH, without prompts and off the window loop.
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use yinz_cli::args::{CliArgs, TerminalArgs};
use yinz_client::remote_failure::{with_host_key_hint, BootstrapCategory, BootstrapError};
use yinz_client::remote_sessions::{self, Discovered, PreparedRemote, RemoteTarget};
use yinz_native_terminal::{
    Ended, Reattach, RemoteExit, RemoteHooks, RemoteSettings, RemoteUpdates,
};
use yinz_process::ssh;
use yinz_runtime::{errors::prelude::*, own_binary::running_image};
use yinz_types::input::native_terminal::RemoteTransport;

const LOCAL_OVERRIDES: &str = "yinz terminal --remote does not support local session, layout, \
     working-directory or data-directory overrides; configure the session on the remote host";

/// Refuse what only a local session could use, before any window or SSH.
fn validate(args: &TerminalArgs, opts: &CliArgs, host: &str) -> Result<()> {
    anyhow::ensure!(
        !args.force_run_commands,
        "--force-run-commands requires an explicitly named local checkpoint"
    );
    anyhow::ensure!(
        args.index.is_none(),
        "yinz terminal --index selects local sessions and cannot be used with --remote"
    );
    anyhow::ensure!(allows_remote(args, opts), "{LOCAL_OVERRIDES}");
    anyhow::ensure!(
        args.session_name.is_some() || !args.create,
        "yinz terminal --remote with --create requires a session name"
    );
    ssh::validate_ssh_host(host).context("validate SSH host")?;
    if let Some(name) = &args.session_name {
        remote_sessions::validate_name(name).context("validate remote session name")?;
    }
    Ok(())
}

fn allows_remote(args: &TerminalArgs, opts: &CliArgs) -> bool {
    args.session_options()
        .is_none_or(|options| options == &Default::default())
        && args.working_directory.is_none()
        && opts.session.is_none()
        && opts.server.is_none()
        && opts.pty_host.is_none()
        && opts.server_termios.is_none()
        && opts.max_panes.is_none()
        && opts.layout.is_none()
        && opts.layout_string.is_none()
        && opts.new_session_with_layout.is_none()
        && opts.data_dir.is_none()
}

/// Discovery's and the whole preparation's deadlines, taken once: discovery keeps
/// `prepare_remote`'s own cap, and both stay within one connection budget and, for a bounded
/// run, within its duration.
pub(crate) fn connect_deadlines(now: Instant, limit: Option<Instant>) -> (Instant, Instant) {
    let bootstrap = limit.map_or(now + remote_sessions::CONNECT_BUDGET, |limit| {
        limit.min(now + remote_sessions::CONNECT_BUDGET)
    });
    (
        bootstrap.min(now + remote_sessions::DISCOVERY_BUDGET),
        bootstrap,
    )
}

fn choose_session(host: &str, rows: &[yinz_cli::session_picker::PickerRow]) -> anyhow::Error {
    let names: Vec<_> = rows
        .iter()
        .filter_map(|row| match &row.destination {
            Some(yinz_cli::session_picker::Destination::Remote { name, .. }) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    anyhow!(
        "Choose a session on {host} with `yinz terminal --remote {host} SESSION`. Sessions on {host}: {}",
        names.join(", ")
    )
}

/// Noninteractive selection, including a fresh session on a confirmed empty host.
fn target(
    host: &str,
    session: Option<&str>,
    create: bool,
    cancelled: &AtomicBool,
    discovery: Instant,
    env: &yinz_types::envs::EnvironmentVariables,
) -> Result<RemoteTarget> {
    match (session, create) {
        (Some(name), true) => Ok(RemoteTarget::Create(name.to_owned())),
        (Some(name), false) => Ok(RemoteTarget::Attach(name.to_owned())),
        (None, _) => {
            let rows = remote_sessions::discover_until(host, cancelled, discovery, env)?;
            ssh::check_cancelled(Some(cancelled))?;
            match remote_sessions::select_discovered(rows) {
                Discovered::Only(name) => Ok(RemoteTarget::Attach(name.into_string())),
                Discovered::Empty => Ok(RemoteTarget::New(None)),
                Discovered::Choose(rows) => Err(choose_session(host, &rows)),
            }
        },
    }
}

/// The SSH environment and transport of this window's own configuration: the files its
/// `--config` and `--config-dir` select on this machine, never the remote host's.
pub(crate) fn read_settings(
    paths: &yinz_runtime::RuntimePaths,
    opts: &CliArgs,
) -> Result<RemoteSettings> {
    let config =
        crate::remote_session::read_local_config(paths, opts).context("read SSH configuration")?;
    Ok(RemoteSettings {
        transport: config.terminal.remote_transport_or_default(),
        quic_keep_alive_ms: config.terminal.quic_keep_alive_ms.unwrap_or_default(),
        env: config.env,
    })
}

/// Finds the `yinz` executable that runs the local end of a QUIC tunnel. Outside in-process tests
/// that is this process's own image, so a window that outlives an install starts its own version.
pub(crate) type TunnelHelper = fn() -> std::io::Result<PathBuf>;

/// Prepare a forward with a window's captured settings. Every native window goes through this, at
/// launch, from the picker, in recovery and as an update's successor.
pub(crate) fn connect(
    sockets: &Path,
    host: &str,
    target: RemoteTarget,
    settings: &RemoteSettings,
    helper: TunnelHelper,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<PreparedRemote> {
    let helper = match settings.transport {
        RemoteTransport::Ssh => None,
        RemoteTransport::Quic => Some(helper().context("find this Yinz for the QUIC tunnel")?),
    };
    remote_sessions::prepare_remote(
        sockets,
        host,
        target,
        helper.as_deref().map(|helper| remote_sessions::QuicTunnel {
            helper,
            keep_alive: settings.quic_keep_alive_ms,
        }),
        &settings.env,
        deadline,
        cancelled,
    )
}

/// Prepare the launch's forward, returning it with the settings read for it, which recovery
/// reuses rather than reading the configuration again.
#[expect(
    clippy::too_many_arguments,
    reason = "the launch's inputs, passed through once"
)]
pub(crate) fn prepare(
    paths: &yinz_runtime::RuntimePaths,
    opts: &CliArgs,
    host: &str,
    session: Option<&str>,
    create: bool,
    helper: TunnelHelper,
    cancelled: &AtomicBool,
    limit: Option<Instant>,
) -> Result<(PreparedRemote, RemoteSettings)> {
    let (discovery, deadline) = connect_deadlines(Instant::now(), limit);
    // Read here, so a configuration that cannot be read reaches the startup error window.
    let settings = read_settings(paths, opts)?;
    let target = target(host, session, create, cancelled, discovery, &settings.env)?;
    let prepared = connect(
        paths.socket_dir(),
        host,
        target,
        &settings,
        helper,
        deadline,
        cancelled,
    )?;
    Ok((prepared, settings))
}

/// The session a recovery reattaches to: always the existing one, by its current name, even
/// when the run started with `--create`. Recovery never creates or resurrects a session.
pub(crate) fn reattach_target(name: &str) -> RemoteTarget {
    RemoteTarget::Attach(name.to_owned())
}

/// How one recovery attempt prepares its forward: the host, target, captured settings, deadline
/// and cancellation flag, as [`connect`] takes them.
pub(crate) type PrepareAttempt = dyn Fn(&str, RemoteTarget, &RemoteSettings, Instant, &AtomicBool) -> Result<PreparedRemote>
    + Send
    + Sync;

/// A window's [`Reattach`] for `host`: each attempt prepares a forward to the session's current
/// name with the settings the launch captured, without reading the configuration again,
/// as the terminal client's recovery does.
pub(crate) fn reattach_with(
    host: String,
    settings: Arc<OnceLock<RemoteSettings>>,
    prepare: Arc<PrepareAttempt>,
) -> Reattach {
    Arc::new(move |name, cancelled, deadline| {
        // The window recovers only after a first frame, which a launch without settings
        // never reaches; retrying could not fix it either.
        let settings = settings.get().ok_or_else(|| {
            anyhow::Error::from(BootstrapError {
                category: BootstrapCategory::Configuration,
                diagnostic: anyhow!("the SSH configuration read at launch is unavailable"),
            })
        })?;
        prepare(&host, reattach_target(name), settings, deadline, cancelled)
            .map_err(|error| with_host_key_hint(error, &host))
    })
}

/// The production [`Reattach`], preparing forwards under this run's socket directory.
pub(crate) fn reattach(
    paths: &yinz_runtime::RuntimePaths,
    host: String,
    settings: Arc<OnceLock<RemoteSettings>>,
    helper: TunnelHelper,
) -> Reattach {
    let sockets = paths.socket_dir().to_owned();
    reattach_with(
        host,
        settings,
        Arc::new(move |host, target, settings, deadline, cancelled| {
            connect(
                &sockets, host, target, settings, helper, deadline, cancelled,
            )
        }),
    )
}

/// The [`Reattach`] to a host with settings the window already holds, which it never reads again:
/// a remote successor's recorded host (#260), a picked one or one a window switches to. It only
/// attaches.
fn attach_host(
    paths: &yinz_runtime::RuntimePaths,
    host: String,
    settings: RemoteSettings,
) -> Reattach {
    reattach(
        paths,
        host,
        Arc::new(OnceLock::from(settings)),
        running_image,
    )
}

/// How the picker prepares the session chosen on a host, with the window's settings.
fn prepare_picked(
    paths: &yinz_runtime::RuntimePaths,
    host: &str,
    target: RemoteTarget,
    settings: &RemoteSettings,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<PreparedRemote> {
    connect(
        paths.socket_dir(),
        host,
        target,
        settings,
        running_image,
        deadline,
        cancelled,
    )
}

/// What every graphical window of this command gets, on each launch route and as an update's
/// successor: how it reaches SSH hosts, and how a signal ends the process.
pub(crate) fn remote_hooks() -> RemoteHooks {
    RemoteHooks {
        reattach: attach_host,
        prepare: prepare_picked,
        exit: RemoteExit {
            publish: crate::remote_commands::publish_exit_signal,
            terminate: crate::remote_commands::exit,
        },
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Launch<'a> {
    Picker,
    Managed(&'a str),
    LocalWindow,
    LocalHeadless,
}

pub(crate) fn route<'a>(args: &TerminalArgs, opts: &'a CliArgs) -> Launch<'a> {
    if !args.headless
        && args.duration_secs.is_none()
        && args.session_name.is_none()
        && opts.session.is_none()
        && args.index.is_none()
    {
        return Launch::Picker;
    }
    match opts.remote.as_deref() {
        Some(host) => Launch::Managed(host),
        None if args.headless => Launch::LocalHeadless,
        None => Launch::LocalWindow,
    }
}

pub(crate) fn run_cli(
    paths: &yinz_runtime::RuntimePaths,
    args: &TerminalArgs,
    opts: &CliArgs,
    finish: impl FnOnce(Result<Ended>) -> Result<()>,
) -> Result<()> {
    match route(args, opts) {
        Launch::Picker => {
            let hosts = if let Some(host) = &opts.remote {
                validate(args, opts, host)?;
                Vec::new()
            } else if !args.create && allows_remote(args, opts) {
                yinz_client::session_discovery::remembered_hosts(
                    paths,
                    &yinz_types::session_destination::Destination::Local,
                )
            } else {
                Vec::new()
            };
            finish(yinz_native_terminal::run_session_picker(
                Arc::new(paths.clone()),
                args.clone(),
                opts.clone(),
                hosts,
                remote_hooks(),
            ))
        },
        Launch::Managed(host) => finish(run(paths, args.clone(), opts.clone(), host.into())),
        Launch::LocalWindow => finish(
            yinz_native_terminal::run_graphical_cli_with_updates(
                Arc::new(paths.clone()),
                args.clone(),
                opts.clone(),
                remote_hooks(),
            )
            .map(|()| Ended::Normally),
        ),
        Launch::LocalHeadless => {
            yinz_native_terminal::run(Arc::new(paths.clone()), args.clone(), opts.clone())
        },
    }
}

/// Run the remote window or capture. Command-line mistakes are returned before any window.
pub(crate) fn run(
    paths: &yinz_runtime::RuntimePaths,
    args: TerminalArgs,
    opts: CliArgs,
    host: String,
) -> Result<Ended> {
    validate(&args, &opts, &host)?;
    // The SSH environment and transport are read once, at launch, and every reconnection
    // reuses them.
    let settings = Arc::new(OnceLock::new());
    let launch = {
        let paths = paths.clone();
        let opts = opts.clone();
        let host = host.clone();
        let session = args.session_name.clone();
        let create = args.create;
        let settings = settings.clone();
        Box::new(move |cancelled: &AtomicBool, limit: Option<Instant>| {
            let (prepared, read) = prepare(
                &paths,
                &opts,
                &host,
                session.as_deref(),
                create,
                running_image,
                cancelled,
                limit,
            )
            .map_err(|error| with_host_key_hint(error, &host))?;
            let _ = settings.set(read);
            Ok(prepared)
        })
    };
    let reattach = reattach(paths, host.clone(), settings.clone(), running_image);
    yinz_native_terminal::run_remote(
        std::sync::Arc::new(paths.clone()),
        args,
        opts,
        host,
        launch,
        reattach,
        remote_hooks(),
        // The interactive window takes part in in-place updates (#260).
        Some(RemoteUpdates { settings }),
    )
}

/// End a remote `yinz terminal` run. Every outcome exits through `remote_commands::exit`, which
/// serializes with a signal's exit and keeps its 128+N status.
pub(crate) fn finish(result: Result<Ended>) -> ! {
    match result {
        Ok(Ended::Normally) => crate::remote_commands::exit(0),
        Ok(Ended::Cancelled(status)) => crate::remote_commands::exit(status),
        Err(error) => {
            if let Some(status) = crate::remote_commands::exit_signal() {
                // The signal closed the forward; that is how this run ended, not an error.
                log::info!("yinz terminal ended by signal ({status}): {error:#}");
            } else {
                // A desktop launch has nowhere to show stderr; the client log keeps the cause.
                log::error!("yinz terminal failed: {error:#}");
                eprintln!("Error: {error:#}");
            }
            crate::remote_commands::exit(1)
        },
    }
}

#[cfg(test)]
#[path = "unit/native_remote.rs"]
mod tests;
