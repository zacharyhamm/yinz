#[path = "manifest_check.rs"]
mod manifest_check;
use dialoguer::Confirm;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use yinz_builtins::{Builtin, Destination};
use yinz_runtime::logging::startup_stage;
use yinz_server::plugin_authoring::manifest;
use yinz_types::internal_ids::SessionName;
use yinz_types::internal_ids::TerminalId;

use yinz_client::{
    os_input_output::get_client_os_input, start_client as start_client_impl, ClientInfo,
};

use {
    yinz_cli::sessions::assert_dead_session, yinz_cli::sessions::assert_session_ne,
    yinz_cli::sessions::delete_session as delete_session_impl,
    yinz_cli::sessions::denied_session_message, yinz_cli::sessions::generate_unique_session_name,
    yinz_cli::sessions::get_active_session, yinz_cli::sessions::no_active_session_message,
    yinz_cli::sessions::print_sessions, yinz_cli::sessions::print_sessions_with_index,
    yinz_cli::sessions::session_listing_error_message,
    yinz_cli::sessions::undeliverable_kill_message,
    yinz_cli::sessions::unresponsive_session_message, yinz_cli::sessions::ActiveSession,
    yinz_cli::sessions::SessionListing, yinz_ipc::probe::SessionProbe,
    yinz_session::sessions::get_resurrectable_sessions, yinz_session::sessions::get_sessions,
    yinz_session::sessions::get_sessions_sorted_by_mtime,
    yinz_session::sessions::get_sessions_with_status,
    yinz_session::sessions::kill_session as kill_session_impl,
    yinz_session::sessions::match_session_name, yinz_session::sessions::resurrection_layout,
    yinz_session::sessions::session_status, yinz_session::sessions::validate_session_name,
    yinz_session::sessions::SessionNameMatch,
};

use miette::{Report, Result};
use yinz_server::start_server_with_selection;
use yinz_server_os::get_server_os_input_from_termios_arg;
use {
    yinz_cli::args::CliArgs, yinz_cli::args::Command, yinz_cli::args::SessionCommand,
    yinz_cli::args::Sessions, yinz_cli::setup::Setup, yinz_config::config::Config,
    yinz_config::config::ConfigError, yinz_types::data::SessionConnection,
    yinz_types::input::actions::Action, yinz_types::input::options::Options,
};

pub(crate) fn list_sessions(
    paths: &yinz_runtime::RuntimePaths,
    no_formatting: bool,
    short: bool,
    reverse: bool,
    exited: bool,
) {
    yinz_cli::sessions::list_sessions(
        paths,
        no_formatting,
        short,
        reverse,
        exited,
        current_session(paths).as_ref(),
    );
}

/// Whether a nameless `yinz attach` may ask which session to attach to: only
/// a person at a terminal can answer.
pub(crate) fn can_pick_a_session() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal()
}

/// A nameless `yinz attach` with several sessions running: a menu that
/// attaches to the session picked, or switches to it when run from inside a
/// session.
fn pick_session_to_attach(
    paths: &yinz_runtime::RuntimePaths,
    remote: Option<(&CliArgs, Vec<String>)>,
) -> SessionName {
    use yinz_cli::session_picker::{Destination, Outcome, PickerRow};
    let mut sessions = yinz_cli::sessions::collect_sessions(paths, false).unwrap_or_else(|e| {
        eprintln!("Error occurred: {:?}", e);
        crate::remote_commands::exit(1);
    });
    if sessions.is_empty() && remote.is_none() {
        eprintln!("No active yinz sessions found.");
        crate::remote_commands::exit(1);
    }
    // Newest first, as the listing this replaces printed them.
    yinz_cli::sessions::sort_sessions(&mut sessions, true);
    let current = current_session(paths);
    let rows = sessions
        .into_iter()
        .map(|(name, age, listing)| PickerRow {
            current: current.as_ref() == Some(&name),
            destination: Some(Destination::Local(name.clone())),
            status: None,
            label: name.to_string(),
            age,
            listing,
        })
        .collect();
    let verb = if current.is_some() {
        "switch"
    } else {
        "attach"
    };
    let (opts, hosts) = match remote {
        Some((opts, hosts)) => (Some(opts), hosts),
        None => (None, Vec::new()),
    };
    // Discovery runs the same SSH as the attach it leads to, so both use the configured env.
    // A config that fails to load is reported by that attach; local picks do not need it.
    let env = match opts {
        Some(opts) if !hosts.is_empty() => crate::remote_session::load_local_config(paths, opts)
            .map(|(config, _)| config.env)
            .unwrap_or_default(),
        _ => Default::default(),
    };
    match crate::session_menu::run(rows, verb, hosts, env) {
        Ok(Outcome::Picked(Destination::Remote { host, name })) => {
            let mut opts = opts.expect("remote picker options").clone();
            if let Some(Command::Sessions(Sessions::Attach { session_name, .. })) =
                &mut opts.command
            {
                *session_name = Some(name.to_string());
            }
            match crate::remote_session::attach(paths, &opts, &host, Some(name.as_str()), false) {
                Ok(code) => crate::remote_commands::exit(code),
                Err(error) => {
                    eprintln!("Error: {error:#}");
                    crate::remote_commands::exit(1);
                },
            }
        },
        Ok(Outcome::Picked(Destination::Local(name))) => name,
        Ok(Outcome::Picked(Destination::StartFresh)) => {
            unreachable!("attach picker has no fresh row")
        },
        Ok(Outcome::Cancelled(message)) => {
            if let Some(message) = message {
                eprintln!("{message}");
            }
            crate::remote_commands::exit(0);
        },
        Ok(Outcome::Interrupted) => crate::remote_commands::exit(130),
        Ok(Outcome::Continue) => crate::remote_commands::exit(0),
        Err(e) => {
            eprintln!("Error occurred: {e}");
            crate::remote_commands::exit(1);
        },
    }
}

fn attach_picked_local_session(
    paths: &yinz_runtime::RuntimePaths,
    name: SessionName,
    config_options: Options,
    config: &Config,
) -> ClientInfo {
    if current_session(paths).is_some() {
        let switch = yinz_cli::args::CliAction::SwitchSession {
            name: name.into_string(),
            tab_position: None,
            pane_id: None,
            layout: None,
            layout_string: None,
            layout_dir: None,
            cwd: None,
        };
        send_action_to_session(paths, switch, None, Some(config.clone()));
        crate::remote_commands::exit(0);
    }
    ClientInfo::Attach(name, config_options)
}

fn sessions_to_kill(
    get_sessions: impl FnOnce()
        -> Result<Vec<(SessionName, Duration, SessionProbe)>, std::io::ErrorKind>,
) -> Result<Vec<(SessionName, Duration)>, std::io::ErrorKind> {
    Ok(get_sessions()?
        .into_iter()
        .filter_map(|(name, age, status)| {
            (!matches!(status, SessionProbe::Absent)).then_some((name, age))
        })
        .collect())
}

pub(crate) fn kill_all_sessions(paths: &yinz_runtime::RuntimePaths, yes: bool) {
    match sessions_to_kill(|| get_sessions_with_status(paths)) {
        Ok(sessions) if sessions.is_empty() => {
            eprintln!("No active yinz sessions found.");
            crate::remote_commands::exit(1);
        },
        Ok(sessions) => {
            if !yes {
                println!("WARNING: this action will kill all sessions.");
                if !Confirm::new()
                    .with_prompt("Do you want to continue?")
                    .interact()
                    .unwrap_or_else(|error| {
                        eprintln!("Could not confirm session termination: {error}");
                        crate::remote_commands::exit(1);
                    })
                {
                    println!("Abort.");
                    crate::remote_commands::exit(1);
                }
            }
            let mut all_delivered = true;
            for session in &sessions {
                if let Err(e) = kill_session_impl(paths, &session.0) {
                    // One unreachable server must not stop the rest being
                    // killed, but it must not be reported as killed either.
                    log::error!("failed to kill session {:?}: {e}", session.0);
                    eprintln!("{}", undeliverable_kill_message(session.0.as_str()));
                    all_delivered = false;
                }
            }
            crate::remote_commands::exit(if all_delivered { 0 } else { 1 });
        },
        Err(e) => {
            eprintln!("Error occurred: {:?}", e);
            crate::remote_commands::exit(1);
        },
    }
}

pub(crate) fn delete_all_sessions(paths: &yinz_runtime::RuntimePaths, yes: bool, force: bool) {
    use std::collections::BTreeMap;
    use yinz_server::background_jobs::scan_session_list_default_dirs;

    let (_live_sessions, resurrectable_map) =
        scan_session_list_default_dirs(paths, &SessionName::default(), &[], &BTreeMap::new());
    let mut resurrectable_sessions: Vec<(SessionName, Duration)> =
        resurrectable_map.into_iter().collect();
    if force {
        for entry in get_resurrectable_sessions(paths) {
            if !resurrectable_sessions.iter().any(|(n, _)| *n == entry.0) {
                resurrectable_sessions.push(entry);
            }
        }
    }
    let dead_sessions =
        match sessions_to_delete(force, resurrectable_sessions, || get_sessions(paths)) {
            Ok(dead_sessions) => dead_sessions,
            Err(kind) => {
                eprintln!("{}", session_listing_error_message(paths, kind));
                crate::remote_commands::exit(1);
            },
        };
    if !yes {
        println!("WARNING: this action will delete all resurrectable sessions.");
        if !Confirm::new()
            .with_prompt("Do you want to continue?")
            .interact()
            .unwrap_or_else(|error| {
                eprintln!("Could not confirm session deletion: {error}");
                crate::remote_commands::exit(1);
            })
        {
            println!("Abort.");
            crate::remote_commands::exit(1);
        }
    }
    for session in &dead_sessions {
        delete_session_impl(paths, session.0.as_str(), force);
    }
    crate::remote_commands::exit(0);
}

fn sessions_to_delete(
    force: bool,
    resurrectable_sessions: Vec<(SessionName, Duration)>,
    get_active_sessions: impl FnOnce() -> Result<Vec<(SessionName, Duration)>, std::io::ErrorKind>,
) -> Result<Vec<(SessionName, Duration)>, std::io::ErrorKind> {
    if force {
        return Ok(resurrectable_sessions);
    }
    let active_sessions: Vec<SessionName> = get_active_sessions()?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    Ok(resurrectable_sessions
        .into_iter()
        .filter(|(name, _)| !active_sessions.contains(name))
        .collect())
}

/// Success requires a completion reply, or an absent session with reclaimed orphans.
fn kill_outcome(
    paths: &yinz_runtime::RuntimePaths,
    probe: Result<SessionProbe, std::io::ErrorKind>,
    complete: impl FnOnce() -> std::io::Result<()>,
    cleanup: impl FnOnce() -> std::result::Result<usize, String>,
) -> std::result::Result<(), String> {
    let shutdown = match probe {
        Ok(SessionProbe::Absent) => None,
        Ok(_) => Some(complete().map_err(|e| format!("server shutdown unconfirmed: {e}"))),
        Err(kind) => Some(Err(session_listing_error_message(paths, kind))),
    };
    if matches!(shutdown, Some(Ok(()))) {
        return Ok(());
    }
    let cleaned = cleanup();
    match (shutdown, cleaned) {
        (None, Ok(count)) if count > 0 => Ok(()),
        (None, Ok(_)) => Err("No session or orphaned pane supervisors found.".to_owned()),
        (None, Err(e)) => Err(format!("orphan cleanup incomplete: {e}")),
        (Some(Err(e)), Ok(_)) => Err(e),
        (Some(Err(e)), Err(cleanup)) => Err(format!("{e}; orphan cleanup incomplete: {cleanup}")),
        (Some(Ok(())), _) => unreachable!(),
    }
}

pub(crate) fn kill_session(paths: &yinz_runtime::RuntimePaths, target_session: &Option<String>) {
    let Some(name) = target_session else {
        eprintln!("Please specify the session name to kill.");
        crate::remote_commands::exit(1);
    };
    if let Err(e) = validate_session_name(name) {
        eprintln!("{e}");
        crate::remote_commands::exit(1);
    }
    let outcome = kill_outcome(
        paths,
        session_status(paths, &SessionName::new(name.clone())),
        || yinz_ipc::ipc::kill_session_with_completion(&paths.socket_dir().join(name)),
        || {
            yinz_process::pty_host::cli::terminate_orphans_of_session(paths.socket_dir(), name)
                .map(|terminated| terminated.len())
                .map_err(|e| format!("{e:#}"))
        },
    );
    match outcome {
        Ok(()) => crate::remote_commands::exit(0),
        Err(e) => {
            eprintln!("Failed to kill session {name:?}: {e}");
            crate::remote_commands::exit(1);
        },
    }
}

pub(crate) fn delete_session(
    paths: &yinz_runtime::RuntimePaths,
    target_session: &Option<String>,
    force: bool,
) {
    match target_session {
        Some(target_session) => {
            if let Err(e) = validate_session_name(target_session) {
                eprintln!("{}", e);
                crate::remote_commands::exit(1);
            }
            assert_dead_session(paths, target_session, force);
            delete_session_impl(paths, target_session, force);
            crate::remote_commands::exit(0);
        },
        None => {
            println!("Please specify the session name to delete.");
            crate::remote_commands::exit(1);
        },
    }
}

fn get_os_input<OsInputOutput>(
    fn_get_os_input: impl FnOnce() -> Result<OsInputOutput, std::io::Error>,
) -> OsInputOutput {
    match fn_get_os_input() {
        Ok(os_input) => os_input,
        Err(e) => {
            eprintln!("failed to open terminal:\n{}", e);
            crate::remote_commands::exit(1);
        },
    }
}

pub(crate) fn restored_agent_observer(
    os: &yinz_server_os::ServerOsInputOutput,
) -> yinz_server::RestoredAgentObserver {
    let os = os.clone();
    std::sync::Arc::new(move |terminal, conversation, publish| {
        os.observe_restored_claude(terminal, conversation, publish)
    })
}

pub(crate) fn start_server(
    paths: &yinz_runtime::RuntimePaths,
    path: PathBuf,
    debug: bool,
    termios: Option<String>,
    named: Option<yinz_runtime::session_checkpoint::NamedStartup>,
) {
    // Set instance-wide debug mode
    if let Err(error) = yinz_runtime::errors::set_debug_mode(debug) {
        eprintln!("Could not start server: {error:#}");
        crate::remote_commands::exit(1);
    }
    let os_input = startup_stage("server.os_backend", || {
        get_os_input(|| get_server_os_input_from_termios_arg(termios.as_deref()))
    });
    if let Err(error) = start_server_with_selection(
        std::sync::Arc::new(paths.clone()),
        Some(restored_agent_observer(&os_input)),
        Box::new(os_input),
        path,
        named,
    ) {
        eprintln!("Could not start server: {error:#}");
        crate::remote_commands::exit(1);
    }
}

fn create_new_client(paths: &yinz_runtime::RuntimePaths) -> ClientInfo {
    ClientInfo::New(generate_unique_session_name_or_exit(paths), None, None)
}

fn find_indexed_session(
    paths: &yinz_runtime::RuntimePaths,
    sessions: Vec<SessionName>,
    config_options: Options,
    index: usize,
    create: bool,
) -> ClientInfo {
    match sessions.get(index) {
        Some(session) => ClientInfo::Attach(session.clone(), config_options),
        None if create => create_new_client(paths),
        None => {
            println!(
                "No session indexed by {} found. The following sessions are active:",
                index
            );
            print_sessions_with_index(sessions, current_session(paths).as_ref());
            crate::remote_commands::exit(1);
        },
    }
}

/// Client entrypoint for all [`yinz_cli::args::CliAction`]
///
/// Checks session to send the action to and attaches with client
pub(crate) fn send_action_to_session(
    paths: &yinz_runtime::RuntimePaths,
    mut cli_action: yinz_cli::args::CliAction,
    requested_session_name: Option<String>,
    config: Option<Config>,
) {
    // A pane ref follows its supervisor across sessions. Send the ref itself so
    // the owning server checks it again when processing the close.
    if let yinz_cli::args::CliAction::ClosePane {
        pane_ref: Some(reference),
        ..
    } = &cli_action
        && requested_session_name.is_none()
        && crate::remote_commands::selected().is_none()
    {
        let (session, _) =
            yinz_process::pane_context::resolve_pane_ref(reference, paths.socket_dir())
                .unwrap_or_else(|error| {
                    eprintln!("{error:#}");
                    crate::remote_commands::exit(1);
                });
        wait_for_command_session(paths, &session);
        return attach_with_cli_client(paths, cli_action, &session, config, None);
    }
    let named_store_action = matches!(
        cli_action,
        yinz_cli::args::CliAction::Projects(_)
            | yinz_cli::args::CliAction::Operations(_)
            | yinz_cli::args::CliAction::Wait(_)
    );
    let (session_name, caller) = resolve_command_session(
        paths,
        requested_session_name,
        "send actions to",
        named_store_action,
    );
    fill_caller_pane(&mut cli_action, caller);
    attach_with_cli_client(paths, cli_action, &session_name, config, caller);
}

/// The configuration a CLI action reads, with the discovered layout dir filled in when it sets
/// none: `actions_from_cli` resolves layouts named by bare name (`--layout dev`, a reconfigure
/// fragment's `NewTab { layout "dev"; }`) only against `options.layout_dir`. Without a loaded
/// configuration only the layout dir is filled in.
fn with_default_layout_dir(config: Option<Config>, search: &yinz_runtime::ConfigSearch) -> Config {
    let mut config = config.unwrap_or_default();
    if config.options.layout_dir.is_none() {
        config.options.layout_dir = search.default_layout_dir();
    }
    config
}

pub(crate) fn command_target(
    paths: &yinz_runtime::RuntimePaths,
    explicit: Option<String>,
) -> (Option<SessionName>, Option<TerminalId>) {
    crate::remote_commands::pane_target(paths, explicit.map(SessionName::new)).unwrap_or_else(
        |error| {
            eprintln!("{error:#}");
            crate::remote_commands::exit(1);
        },
    )
}

pub(crate) fn fill_caller_pane(action: &mut yinz_cli::args::CliAction, caller: Option<TerminalId>) {
    match action {
        yinz_cli::args::CliAction::AgentReport { pane_id, .. }
        | yinz_cli::args::CliAction::SetPaneColor { pane_id, .. }
            if pane_id.is_none() =>
        {
            *pane_id = caller.map(|id| id.to_string());
        },
        _ => {},
    }
}

pub(crate) fn current_session(paths: &yinz_runtime::RuntimePaths) -> Option<SessionName> {
    yinz_process::pane_context::current_pane(paths.socket_dir())
        .ok()
        .flatten()
        .map(|(session, _)| session)
}

/// The session a `yinz subscribe` / `yinz events` client attaches to: the one running, the
/// one asked for, or the one this shell is inside. Anything else is an error naming the choices,
/// with `purpose` finishing the sentence ("subscribe to", "stream events from").
pub(crate) fn resolve_session_for_stream(
    paths: &yinz_runtime::RuntimePaths,
    requested_session_name: Option<String>,
    purpose: &str,
) -> SessionName {
    resolve_session_for_command(paths, requested_session_name, purpose).0
}

pub(crate) fn resolve_session_for_command(
    paths: &yinz_runtime::RuntimePaths,
    requested_session_name: Option<String>,
    purpose: &str,
) -> (SessionName, Option<TerminalId>) {
    resolve_command_session(paths, requested_session_name, purpose, false)
}

fn resolve_command_session(
    paths: &yinz_runtime::RuntimePaths,
    requested_session_name: Option<String>,
    purpose: &str,
    names_only: bool,
) -> (SessionName, Option<TerminalId>) {
    if let Some(target) = crate::remote_commands::selected() {
        return (target.name.clone(), None);
    }
    let (requested_session_name, caller) = command_target(paths, requested_session_name);
    if let Some(session_name) = requested_session_name {
        wait_for_command_session(paths, &session_name);
        return (session_name, caller);
    }
    let session = match get_active_session(paths) {
        ActiveSession::None => {
            eprintln!("{}", no_active_session_message(paths));
            crate::remote_commands::exit(1);
        },
        ActiveSession::One(session_name) => session_name,
        ActiveSession::Many => {
            eprintln!(
                "Please specify the session name to {purpose}. The following sessions are active:"
            );
            if names_only {
                for (name, _) in get_sessions(paths).unwrap_or_default() {
                    eprintln!("{name}");
                }
            } else {
                match yinz_cli::sessions::collect_sessions(paths, false) {
                    Ok(sessions) => print_sessions(sessions, false, false, true, None),
                    Err(error) => eprintln!("Error occurred: {error:?}"),
                }
            }
            crate::remote_commands::exit(1);
        },
    };
    (session, caller)
}

fn wait_for_command_session(paths: &yinz_runtime::RuntimePaths, session_name: &SessionName) {
    command_session_ready(paths, session_name, Duration::from_secs(30), |name| {
        session_status(paths, name)
    })
    .unwrap_or_else(|error| {
        eprintln!("{error}");
        crate::remote_commands::exit(1);
    });
}

fn command_session_ready(
    paths: &yinz_runtime::RuntimePaths,
    session_name: &SessionName,
    within: Duration,
    probe: impl FnMut(&SessionName) -> Result<SessionProbe, std::io::ErrorKind>,
) -> Result<(), String> {
    validate_session_name(session_name.as_str())?;
    let status = settled_status(session_name, within, probe);
    match named_session_exists_or_error(paths, session_name, status)? {
        true => Ok(()),
        false => Err(format!("Session '{session_name}' not found.")),
    }
}

/// Probe until the session does more than fail to answer, or `within` runs out.
fn settled_status(
    session_name: &SessionName,
    within: Duration,
    mut probe: impl FnMut(&SessionName) -> Result<SessionProbe, std::io::ErrorKind>,
) -> Result<SessionProbe, std::io::ErrorKind> {
    let deadline = std::time::Instant::now() + within;
    loop {
        let status = probe(session_name);
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if status != Ok(SessionProbe::Unresponsive) || remaining.is_zero() {
            return status;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(100)));
        if std::time::Instant::now() >= deadline {
            return status;
        }
    }
}

/// How long attaching waits for a busy session, such as one still starting on a slow disk.
const ATTACH_READY_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether a session to attach to or watch exists. Exits if it cannot be used.
fn attachable_session_exists(paths: &yinz_runtime::RuntimePaths, name: &SessionName) -> bool {
    let status = settled_status(name, ATTACH_READY_TIMEOUT, |name| {
        session_status(paths, name)
    });
    named_session_exists_or_error(paths, name, status).unwrap_or_else(|error| {
        eprintln!("{error}");
        crate::remote_commands::exit(1);
    })
}

/// Match a session to attach to or watch. Listings leave out a session that is too busy to
/// answer, so one named in full is waited for. Otherwise it would
/// be reported missing, or a longer name starting with it would be chosen instead.
fn match_ready_session(
    paths: &yinz_runtime::RuntimePaths,
    prefix: &str,
) -> Result<SessionNameMatch, std::io::ErrorKind> {
    let matched = match_session_name(paths, prefix)?;
    if matches!(matched, SessionNameMatch::Exact(_)) || validate_session_name(prefix).is_err() {
        return Ok(matched);
    }
    let name = SessionName::new(prefix);
    Ok(match attachable_session_exists(paths, &name) {
        true => SessionNameMatch::Exact(name),
        false => matched,
    })
}

#[cfg(test)]
#[path = "unit/command_session.rs"]
mod command_session_tests;

pub(crate) fn subscribe_to_session(
    paths: &yinz_runtime::RuntimePaths,
    subscribe_cli: yinz_cli::args::SubscribeCli,
    requested_session_name: Option<String>,
    _config: Option<Config>,
) {
    let session_name = resolve_session_for_stream(paths, requested_session_name, "subscribe to");
    let os_input = get_os_input(yinz_client::os_input_output::get_cli_client_os_input);
    match crate::remote_commands::selected() {
        Some(target) => crate::remote_commands::finish_stream(
            yinz_client::cli_client::start_subscribe_client_at(
                Box::new(os_input),
                target,
                subscribe_cli,
            ),
        ),
        None => yinz_client::cli_client::start_subscribe_client(
            Box::new(os_input),
            paths,
            &session_name,
            subscribe_cli,
        ),
    }
}

pub(crate) fn stream_session_events(
    paths: &yinz_runtime::RuntimePaths,
    events_cli: yinz_cli::args::EventsCli,
    requested_session_name: Option<String>,
    _config: Option<Config>,
) {
    let session_name =
        resolve_session_for_stream(paths, requested_session_name, "stream events from");
    let os_input = get_os_input(yinz_client::os_input_output::get_cli_client_os_input);
    match crate::remote_commands::selected() {
        Some(target) => crate::remote_commands::finish_stream(
            yinz_client::cli_client::start_events_client_at(Box::new(os_input), target, events_cli),
        ),
        None => yinz_client::cli_client::start_events_client(
            Box::new(os_input),
            paths,
            &session_name,
            events_cli,
        ),
    }
}

fn attach_with_cli_client(
    paths: &yinz_runtime::RuntimePaths,
    cli_action: yinz_cli::args::CliAction,
    session_name: &SessionName,
    config: Option<Config>,
    caller: Option<TerminalId>,
) {
    let caller = action_caller(&cli_action, caller);
    if let yinz_cli::args::CliAction::Wait(request) = cli_action {
        match yinz_client::wait_client::wait(
            &crate::remote_commands::target(paths, session_name),
            request,
        ) {
            Ok(result) => {
                println!("{result}");
                crate::remote_commands::exit(0);
            },
            Err(error) => {
                eprintln!("{error:#}");
                crate::remote_commands::exit(1);
            },
        }
    }
    let service_action = match &cli_action {
        yinz_cli::args::CliAction::Projects(command) => Some(command.action()),
        yinz_cli::args::CliAction::Operations(command) => {
            Some(command.action(&mut std::io::stdin()))
        },
        _ => None,
    };
    if let Some(action) = service_action {
        let result = action.map_err(anyhow::Error::msg).and_then(|action| {
            yinz_client::store_client::request(
                &crate::remote_commands::target(paths, session_name),
                action,
                caller,
            )
        });
        match result {
            Ok(data) => {
                println!("{data}");
                crate::remote_commands::exit(0);
            },
            Err(error) => {
                eprintln!("{error:#}");
                crate::remote_commands::exit(1);
            },
        }
    }
    let os_input = get_os_input(yinz_client::os_input_output::get_cli_client_os_input);
    let path_resolution = if crate::remote_commands::selected().is_some() {
        yinz_cli::actions::PathResolution::Session
    } else {
        yinz_cli::actions::PathResolution::Local(Box::new(|| {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
        }))
    };
    let config = with_default_layout_dir(config, paths.config());
    match yinz_cli::actions::actions_from_cli(cli_action, path_resolution, Some(config)) {
        Ok(actions) => {
            let exit_status = match crate::remote_commands::selected() {
                Some(target) => yinz_client::cli_client::start_cli_client_at(
                    Box::new(os_input),
                    target,
                    actions,
                    caller,
                ),
                None => yinz_client::cli_client::start_cli_client(
                    Box::new(os_input),
                    paths,
                    session_name,
                    actions,
                    caller,
                ),
            };
            crate::remote_commands::exit(exit_status);
        },
        Err(e) => {
            eprintln!("{}", e);
            log::error!("Error sending action: {}", e);
            crate::remote_commands::exit(2);
        },
    }
}

/// Notifications may name their activation target even when sent outside that pane.
fn action_caller(
    action: &yinz_cli::args::CliAction,
    caller: Option<TerminalId>,
) -> Option<TerminalId> {
    match action {
        yinz_cli::args::CliAction::Notify {
            pane_id: Some(id), ..
        } => Some(TerminalId::new(*id)),
        _ => caller,
    }
}

fn attach_with_session_index(
    paths: &yinz_runtime::RuntimePaths,
    config_options: Options,
    index: usize,
    create: bool,
) -> ClientInfo {
    // Ignore the session_name when `--index` is provided
    match get_sessions_sorted_by_mtime(paths) {
        Ok(sessions) if sessions.is_empty() => {
            if create {
                create_new_client(paths)
            } else {
                eprintln!("No active yinz sessions found.");
                crate::remote_commands::exit(1);
            }
        },
        Ok(sessions) => find_indexed_session(paths, sessions, config_options, index, create),
        Err(e) => {
            eprintln!("Error occurred: {:?}", e);
            crate::remote_commands::exit(1);
        },
    }
}

fn named_session_exists_or_error(
    paths: &yinz_runtime::RuntimePaths,
    session_name: &SessionName,
    probe: Result<SessionProbe, std::io::ErrorKind>,
) -> Result<bool, String> {
    match probe {
        Ok(SessionProbe::Alive) => Ok(true),
        Ok(SessionProbe::Absent) => Ok(false),
        Ok(SessionProbe::Unresponsive) => Err(unresponsive_session_message(session_name.as_str())),
        Ok(SessionProbe::Denied) => Err(denied_session_message(session_name.as_str())),
        Err(kind) => Err(session_listing_error_message(paths, kind)),
    }
}

/// `picker` is the config to switch sessions with when no name is given and
/// the choice is put to the person; `None` lists the sessions and exits instead.
fn attach_with_session_name(
    paths: &yinz_runtime::RuntimePaths,
    session_name: Option<SessionName>,
    config_options: Options,
    create: bool,
    picker: Option<&Config>,
) -> ClientInfo {
    match &session_name {
        Some(session) if create => {
            if attachable_session_exists(paths, session) {
                ClientInfo::Attach(session_name.unwrap(), config_options)
            } else {
                ClientInfo::New(session_name.unwrap(), None, None)
            }
        },
        Some(prefix) => match match_ready_session(paths, prefix.as_str()) {
            Ok(SessionNameMatch::UniquePrefix(s)) | Ok(SessionNameMatch::Exact(s)) => {
                ClientInfo::Attach(s, config_options)
            },
            Ok(SessionNameMatch::AmbiguousPrefix(sessions)) => {
                println!(
                    "Ambiguous selection: multiple sessions names start with '{}':",
                    prefix
                );
                print_sessions(
                    sessions
                        .iter()
                        .map(|s| (s.clone(), Duration::default(), SessionListing::Running))
                        .collect(),
                    false,
                    false,
                    true,
                    current_session(paths).as_ref(),
                );
                crate::remote_commands::exit(1);
            },
            Ok(SessionNameMatch::None) => {
                eprintln!("No session with the name '{}' found!", prefix);
                crate::remote_commands::exit(1);
            },
            Err(kind) => {
                eprintln!("{}", session_listing_error_message(paths, kind));
                crate::remote_commands::exit(1);
            },
        },
        None => match get_active_session(paths) {
            ActiveSession::None if create => create_new_client(paths),
            ActiveSession::None => {
                eprintln!("No active yinz sessions found.");
                crate::remote_commands::exit(1);
            },
            ActiveSession::One(session_name) => ClientInfo::Attach(session_name, config_options),
            ActiveSession::Many => match picker {
                Some(config) => attach_picked_local_session(
                    paths,
                    pick_session_to_attach(paths, None),
                    config_options,
                    config,
                ),
                None => {
                    println!("Please specify the session to attach to, either by using the full name or a unique prefix.\nThe following sessions are active:");
                    match yinz_cli::sessions::collect_sessions(paths, false) {
                        Ok(sessions) if sessions.is_empty() => {
                            eprintln!("No active yinz sessions found.");
                            crate::remote_commands::exit(1);
                        },
                        Ok(sessions) => {
                            print_sessions(
                                sessions,
                                false,
                                false,
                                true,
                                current_session(paths).as_ref(),
                            );
                            crate::remote_commands::exit(0);
                        },
                        Err(error) => {
                            eprintln!("Error occurred: {error:?}");
                            crate::remote_commands::exit(1);
                        },
                    }
                },
            },
        },
    }
}

fn handle_client_outcome(outcome: yinz_client::ClientOutcome) -> Option<SessionConnection> {
    if outcome.exit_status != 0 {
        crate::remote_commands::exit(outcome.exit_status);
    }
    outcome.reconnect_to_session
}

pub(crate) fn start_client(paths: &yinz_runtime::RuntimePaths, opts: CliArgs) {
    // Remote destinations must not depend on the local default layout.
    let mut picked_session = if matches!(
        &opts.command,
        Some(Command::Sessions(Sessions::Attach {
            session_name: None,
            index: None,
            create: false,
            create_background: false,
            force_run_commands: false,
            options: None,
        }))
    ) && can_pick_a_session()
    {
        let hosts = yinz_client::session_discovery::remembered_hosts(
            paths,
            &yinz_types::session_destination::Destination::Local,
        );
        (!hosts.is_empty()).then(|| pick_session_to_attach(paths, Some((&opts, hosts))))
    } else {
        None
    };
    let (
        config,
        client_layout_info,
        config_options,
        mut config_without_layout,
        mut config_options_without_layout,
    ) = match startup_stage("cli.setup", || Setup::from_cli_args(&opts, paths)) {
        Ok(results) => results,
        Err(e) => {
            log::error!("startup trace: client configuration failed");
            if let ConfigError::KdlError(error) = e {
                let report: Report = error.into();
                eprintln!("{:?}", report);
            } else {
                eprintln!("{}", e);
            }
            crate::remote_commands::exit(1);
        },
    };

    let mut reconnect_to_session: Option<SessionConnection> = None;
    let os_input = startup_stage("cli.open_terminal", || get_os_input(get_client_os_input));
    loop {
        let os_input = os_input.clone();
        let mut config = config.clone();
        let mut config_options = config_options.clone();
        let mut opts = opts.clone();
        let mut is_a_reconnect = false;
        let mut should_create_detached = false;
        let mut layout_info = client_layout_info.clone();
        let mut new_session_cwd = None;

        if let Some(reconnect_to_session) = &reconnect_to_session {
            // this is integration code to make session reconnects work with this existing,
            // untested and pretty involved function
            //
            // ideally, we should write tests for this whole function and refctor it
            reload_config_from_disk(
                paths,
                &mut config_without_layout,
                &mut config_options_without_layout,
                &opts,
            );
            if reconnect_to_session.name.is_some() {
                opts.command = Some(Command::Sessions(Sessions::Attach {
                    session_name: reconnect_to_session
                        .name
                        .clone()
                        .map(SessionName::into_string),
                    create: true,
                    create_background: false,
                    force_run_commands: false,
                    index: None,
                    options: None,
                }));
            } else {
                opts.command = None;
                opts.session = None;
                config_options.attach_to_session = None;
            }

            if let Some(reconnect_layout) = &reconnect_to_session.layout {
                layout_info = Some(reconnect_layout.clone());
            }
            if let Some(cwd) = &reconnect_to_session.cwd {
                new_session_cwd = Some(cwd.clone());
            }
            config = config_without_layout.clone();
            config_options = config_options_without_layout.clone();
            is_a_reconnect = true;
        }

        let start_client_plan = |session_name: SessionName| {
            startup_stage("cli.validate_session_name", || {
                assert_session_ne(paths, session_name.as_str());
            });
        };

        if !is_a_reconnect
            && opts.command.is_none()
            && opts.session.is_none()
            && config_options.session_name.is_none()
            && opts.layout.is_none()
            && opts.layout_string.is_none()
            && opts.new_session_with_layout.is_none()
            && current_session(paths).is_none()
            && can_pick_a_session()
        {
            match crate::recovery::local(paths) {
                Ok(Some(name)) => {
                    opts.command = Some(Command::Sessions(Sessions::Attach {
                        session_name: Some(name),
                        create: true,
                        create_background: false,
                        force_run_commands: false,
                        index: None,
                        options: None,
                    }))
                },
                Ok(None) => {},
                Err(error) => {
                    eprintln!("{error:#}");
                    crate::remote_commands::exit(1);
                },
            }
        }
        if let Some(Command::Sessions(Sessions::Attach {
            session_name,
            create,
            create_background,
            force_run_commands,
            index,
            options,
        })) = opts.command.clone()
        {
            let config_options = match options.as_deref() {
                Some(SessionCommand::Options(o)) => {
                    yinz_cli::options::merge_from_cli(&config_options, o.to_owned().into())
                },
                None => config_options,
            };
            let session_name = session_name.map(SessionName::new);
            should_create_detached = create_background;

            let mut client = if let Some(name) = picked_session.take() {
                attach_picked_local_session(paths, name, config_options.clone(), &config)
            } else if let Some(idx) = index {
                attach_with_session_index(
                    paths,
                    config_options.clone(),
                    idx,
                    create || should_create_detached,
                )
            } else {
                let session_exists = session_name
                    .as_ref()
                    .map(|session_name| attachable_session_exists(paths, session_name))
                    .unwrap_or(false);
                let resurrection_layout =
                    session_name
                        .as_ref()
                        .and_then(|s| match resurrection_layout(paths, s) {
                            Ok(layout) => layout,
                            Err(e) => {
                                eprintln!("{}", e);
                                crate::remote_commands::exit(2);
                            },
                        });
                if (create || should_create_detached)
                    && !session_exists
                    && resurrection_layout.is_none()
                {
                    session_name.clone().map(start_client_plan);
                }
                match (session_name.as_ref(), resurrection_layout) {
                    (Some(session_name), Some(mut resurrection_layout)) if !session_exists => {
                        if force_run_commands {
                            resurrection_layout.recursively_add_start_suspended(Some(false));
                        }
                        ClientInfo::Resurrect(
                            session_name.clone(),
                            paths.session_layout_cache_file(session_name),
                            force_run_commands,
                            new_session_cwd.clone(),
                        )
                    },
                    _ => attach_with_session_name(
                        paths,
                        session_name,
                        config_options.clone(),
                        create || should_create_detached,
                        (!should_create_detached && can_pick_a_session()).then_some(&config),
                    ),
                }
            };

            if let Some(val) = current_session(paths)
                && &val == client.get_session_name()
            {
                eprintln!("You are trying to attach to the current session (\"{}\"). Yinz does not support nesting a session in itself.", val);
                crate::remote_commands::exit(1);
            }

            if let Some(layout_info) = layout_info {
                client.set_layout_info(layout_info);
            }

            if let Some(new_session_cwd) = new_session_cwd {
                client.set_cwd(new_session_cwd);
            }

            let tab_number_to_focus = reconnect_to_session.as_ref().and_then(|r| r.tab_position);
            let pane_id_to_focus = reconnect_to_session.as_ref().and_then(|r| r.pane_id);
            reconnect_to_session = handle_client_outcome(start_client_impl(
                std::sync::Arc::new(paths.clone()),
                Box::new(os_input),
                opts,
                config,
                config_options,
                client,
                tab_number_to_focus,
                pane_id_to_focus,
                is_a_reconnect,
                should_create_detached,
                None, // startup cancellation
            ));
        } else {
            if let Some(session_name) = opts.session.clone().map(SessionName::new) {
                start_client_plan(session_name.clone());
                reconnect_to_session = handle_client_outcome(start_client_impl(
                    std::sync::Arc::new(paths.clone()),
                    Box::new(os_input),
                    opts,
                    config,
                    config_options,
                    ClientInfo::New(session_name, layout_info, new_session_cwd),
                    None,
                    None,
                    is_a_reconnect,
                    should_create_detached,
                    None, // startup cancellation
                ));
            } else {
                if let Some(session_name) = config_options.session_name.as_ref() {
                    if let Some(val) = current_session(paths) {
                        // This prevents the same type of recursion as above, only that here we
                        // don't get the command to "attach", but to start a new session instead.
                        // This occurs for example when declaring the session name inside a layout
                        // file and then, from within this session, trying to open a new yinz
                        // session with the same layout. This causes an infinite recursion in the
                        // `yinz_pty::terminal_bytes::listen` task, flooding the server and
                        // clients with infinite `Render` requests.
                        if *session_name == val {
                            eprintln!("You are trying to attach to the current session (\"{}\"). Yinz does not support nesting a session in itself.", session_name);
                            crate::remote_commands::exit(1);
                        }
                    }
                    match config_options.attach_to_session {
                        Some(true) => {
                            let client = attach_with_session_name(
                                paths,
                                Some(session_name.clone()),
                                config_options.clone(),
                                true,
                                None,
                            );
                            reconnect_to_session = handle_client_outcome(start_client_impl(
                                std::sync::Arc::new(paths.clone()),
                                Box::new(os_input),
                                opts,
                                config,
                                config_options,
                                client,
                                None,
                                None,
                                is_a_reconnect,
                                should_create_detached,
                                None, // startup cancellation
                            ));
                        },
                        _ => {
                            start_client_plan(session_name.clone());
                            reconnect_to_session = handle_client_outcome(start_client_impl(
                                std::sync::Arc::new(paths.clone()),
                                Box::new(os_input),
                                opts,
                                config,
                                config_options.clone(),
                                ClientInfo::New(session_name.clone(), layout_info, new_session_cwd),
                                None,
                                None,
                                is_a_reconnect,
                                should_create_detached,
                                None, // startup cancellation
                            ));
                        },
                    }
                    if reconnect_to_session.is_some() {
                        continue;
                    }
                    // after we detach, this happens and so we need to exit before the rest of the
                    // function happens
                    crate::remote_commands::exit(0);
                }

                let session_name = generate_unique_session_name_or_exit(paths);
                start_client_plan(session_name.clone());
                reconnect_to_session = handle_client_outcome(start_client_impl(
                    std::sync::Arc::new(paths.clone()),
                    Box::new(os_input),
                    opts,
                    config,
                    config_options,
                    ClientInfo::New(session_name, layout_info, new_session_cwd),
                    None,
                    None,
                    is_a_reconnect,
                    should_create_detached,
                    None, // startup cancellation
                ));
            }
        }
        if reconnect_to_session.is_none() {
            break;
        }
    }
}

fn generate_unique_session_name_or_exit(paths: &yinz_runtime::RuntimePaths) -> SessionName {
    let Some(unique_session_name) = generate_unique_session_name(paths) else {
        eprintln!("Failed to generate a unique session name, giving up");
        crate::remote_commands::exit(1);
    };
    unique_session_name
}

pub(crate) fn list_aliases(paths: &yinz_runtime::RuntimePaths, opts: CliArgs) {
    let (config, _layout, _config_options, _config_without_layout, _config_options_without_layout) =
        match Setup::from_cli_args(&opts, paths) {
            Ok(results) => results,
            Err(e) => {
                if let ConfigError::KdlError(error) = e {
                    let report: Report = error.into();
                    eprintln!("{:?}", report);
                } else {
                    eprintln!("{}", e);
                }
                crate::remote_commands::exit(1);
            },
        };
    for alias in config.plugins.list() {
        println!("{}", alias);
    }
    crate::remote_commands::exit(0);
}

pub(crate) fn watch_session(
    paths: &yinz_runtime::RuntimePaths,
    session_name: Option<String>,
    opts: CliArgs,
) {
    // A remote session has its own layout: a local default layout must not stop a remote watcher.
    let setup = if crate::remote_commands::selected().is_some() {
        Setup::config_without_layout(&opts, paths)
    } else {
        Setup::from_cli_args(&opts, paths).map(|(config, _, options, _, _)| (config, options))
    };
    let (config, config_options) = match setup {
        Ok(results) => results,
        Err(e) => {
            if let ConfigError::KdlError(error) = e {
                let report: Report = error.into();
                eprintln!("{:?}", report);
            } else {
                eprintln!("{}", e);
            }
            crate::remote_commands::exit(1);
        },
    };

    let session_name = session_name.or(opts.session.clone());
    // Resolve the session name to watch
    let client_info = if let Some(target) = crate::remote_commands::selected() {
        ClientInfo::RemoteWatch(target.clone())
    } else {
        match &session_name {
            Some(prefix) => match match_ready_session(paths, prefix.as_str()) {
                Ok(SessionNameMatch::UniquePrefix(s)) | Ok(SessionNameMatch::Exact(s)) => {
                    ClientInfo::Watch(s, config_options.clone())
                },
                Ok(SessionNameMatch::AmbiguousPrefix(sessions)) => {
                    eprintln!(
                        "Ambiguous selection: multiple sessions names start with '{}':",
                        prefix
                    );
                    print_sessions(
                        sessions
                            .iter()
                            .map(|s| (s.clone(), Duration::default(), SessionListing::Running))
                            .collect(),
                        false,
                        false,
                        true,
                        current_session(paths).as_ref(),
                    );
                    crate::remote_commands::exit(1);
                },
                Ok(SessionNameMatch::None) => {
                    eprintln!("No session with the name '{}' found!", prefix);
                    crate::remote_commands::exit(1);
                },
                Err(kind) => {
                    eprintln!("{}", session_listing_error_message(paths, kind));
                    crate::remote_commands::exit(1);
                },
            },
            None if yinz_process::pane_context::inside_pane() => ClientInfo::Watch(
                resolve_session_for_stream(paths, None, "watch"),
                config_options.clone(),
            ),
            None => match get_active_session(paths) {
                ActiveSession::None => {
                    eprintln!("No active yinz sessions found.");
                    crate::remote_commands::exit(1);
                },
                ActiveSession::One(name) => ClientInfo::Watch(name, config_options.clone()),
                ActiveSession::Many => {
                    eprintln!("Please specify the session name to watch.");
                    crate::remote_commands::exit(1);
                },
            },
        }
    };
    let mut opts = opts.clone();
    opts.session = Some(client_info.get_session_name().to_string());

    let os_input = get_os_input(get_client_os_input);

    // Start the watcher client
    handle_client_outcome(start_client_impl(
        std::sync::Arc::new(paths.clone()),
        Box::new(os_input),
        opts,
        config,
        config_options,
        client_info,
        None,  // tab_number_to_focus
        None,  // pane_id_to_focus
        false, // is_a_reconnect
        false, // should_create_detached
        crate::remote_commands::take_startup_cancellation(),
    ));
}

fn reload_config_from_disk(
    paths: &yinz_runtime::RuntimePaths,
    config_without_layout: &mut Config,
    config_options_without_layout: &mut Options,
    opts: &CliArgs,
) {
    match Setup::from_cli_args(opts, paths) {
        Ok((_, _, _, reloaded_config_without_layout, reloaded_config_options_without_layout)) => {
            *config_without_layout = reloaded_config_without_layout;
            *config_options_without_layout = reloaded_config_options_without_layout;
        },
        Err(e) => {
            log::error!("Failed to reload config: {}", e);
        },
    };
}

#[cfg(unix)]
pub(crate) fn pty_hosts(
    paths: &yinz_runtime::RuntimePaths,
    command: yinz_cli::args::PtyHosts,
) -> anyhow::Result<()> {
    use yinz_cli::args::PtyHosts as PtyHostsCli;
    use yinz_server::pty_host::cli;
    match command {
        PtyHostsCli::List { json, host } => match host {
            Some(host) => cli::remote_list(paths.socket_dir(), &host, json),
            None => cli::list(paths.socket_dir(), json),
        },
        PtyHostsCli::Kill { host_id } => cli::kill(paths.socket_dir(), &host_id),
        PtyHostsCli::KillAll => cli::kill_all(paths.socket_dir()),
        // Handled by `pty_host_adopt`: it needs a session, which the rest of this
        // command deliberately does not.
        PtyHostsCli::Adopt { .. } => Ok(()),
    }
}

/// `yinz pty-host adopt` — put a surviving pane back on screen.
///
/// Resolves the supervisor here, where the failures are legible without a
/// session, then hands the pane to one as an ordinary CLI action.
#[cfg(unix)]
pub(crate) fn pty_host_adopt(
    paths: &yinz_runtime::RuntimePaths,
    command: yinz_cli::args::PtyHosts,
    requested_session_name: Option<String>,
    config: Option<Config>,
) {
    use yinz_cli::args::PtyHosts as PtyHostsCli;
    use yinz_server::pty_host::cli;
    use yinz_types::input::actions::warp_placement;

    let PtyHostsCli::Adopt {
        host_id,
        host,
        session,
        focused_tab,
        floating,
    } = command
    else {
        return;
    };

    let (session, caller) = command_target(paths, session.or(requested_session_name));
    let session = session.map(SessionName::into_string);
    // With `--host`, `host_id` is a broker pane token rather than a local
    // supervisor id, and the broker on that machine is the only thing that can
    // resolve it.
    let resolved = match &host {
        Some(host) => cli::remote_adopt_request(paths.socket_dir(), host, &host_id, session),
        None => cli::adopt_request(paths.socket_dir(), &host_id, session),
    };
    let (session, payload) = match resolved {
        Ok(resolved) => resolved,
        Err(e) => {
            eprintln!("Error: {e:#}");
            crate::remote_commands::exit(1);
        },
    };

    let os_input = get_os_input(yinz_client::os_input_output::get_cli_client_os_input);
    let exit_status = yinz_client::cli_client::start_cli_client(
        Box::new(os_input),
        paths,
        &SessionName::new(session),
        vec![Action::AdoptPane {
            payload: Box::new(payload),
            placement: warp_placement(focused_tab, floating),
        }],
        caller,
    );
    let _ = config;
    crate::remote_commands::exit(exit_status);
}

/// `yinz plugins ...`: the plugin folder is the session's - `user_plugin_dir` in the config,
/// or `<config dir>/plugins` - so what is written here is what `plugin_reload` and a layout's
/// `file:` location find.
pub(crate) fn plugins(
    paths: &yinz_runtime::RuntimePaths,
    command: yinz_cli::args::Plugins,
    opts: &CliArgs,
) -> anyhow::Result<()> {
    use yinz_cli::args::Plugins::{Edit, Format, Test, Write};
    let scheme_operation = matches!(
        command,
        Edit { .. } | Format { .. } | Test { .. } | Write { .. }
    );
    run_plugins(paths, command, opts).map_err(|error| {
        // Render refusal diagnostics only here so library callers retain typed errors.
        if scheme_operation && let Some(message) = manifest::file_diagnostic(&error) {
            return anyhow::Error::msg(message);
        }
        error
    })
}

fn run_plugins(
    paths: &yinz_runtime::RuntimePaths,
    command: yinz_cli::args::Plugins,
    opts: &CliArgs,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use yinz_cli::args::Plugins as PluginsCli;
    let selection = if matches!(command, PluginsCli::Log { .. }) {
        Config::select_named_config(
            opts.config.as_deref(),
            opts.config_dir.as_deref(),
            paths.config(),
        )
        .ok()
    } else {
        None
    };
    let mut config_error = None;
    let (config, choice) = if let Some((config, choice)) = selection {
        (Some(config), Some(choice))
    } else if matches!(
        command,
        PluginsCli::Install { .. }
            | PluginsCli::Update { .. }
            | PluginsCli::Status { .. }
            | PluginsCli::Reload { .. }
            | PluginsCli::Start { .. }
            | PluginsCli::Stop { .. }
            | PluginsCli::Check { .. }
    ) {
        yinz_config::config::Config::validate_plugin_overlays(
            opts.config.as_deref(),
            opts.config_dir.as_deref(),
            paths.config(),
        )
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        (
            Some(
                yinz_cli::setup::load_config(opts, paths)
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?,
            ),
            None,
        )
    } else {
        (
            yinz_cli::setup::load_config(opts, paths)
                .inspect_err(|error| {
                    config_error = Some(error.diagnostic_message());
                })
                .ok(),
            None,
        )
    };
    let (user_dir, site_dir) = plugin_search_dirs(
        paths.config(),
        config.as_ref(),
        choice.as_ref(),
        opts.config_dir.as_deref(),
    );
    let plugin_dir = || {
        user_dir.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "no plugin folder is configured; set `user_plugin_dir` in the config or pass \
             --config-dir"
            )
        })
    };
    let dir = plugin_dir().ok();
    // On implicit first startup, system layers can supply site assets while the
    // per-user bootstrap directory is still absent (Config::select_named_config).
    let bootstrap = if opts.config.is_none()
        && opts.config_dir.is_none()
        && config
            .as_ref()
            .is_some_and(|c| c.options.user_plugin_dir.is_none())
        && let Some(layers) = dir.as_deref().and_then(std::path::Path::parent)
        && let Some(user) = paths.config().user_bootstrap_dir(Some(layers))
        && user != layers
        && !layers
            .join(yinz_config::config::DEFAULT_CONFIG_FILE_NAME)
            .exists()
    {
        yinz_runtime::home::user_plugin_dir_for(None, Some(user))
    } else {
        None
    };
    let offline = manifest_check::Targets {
        config: config.as_ref(),
        dir,
        bootstrap,
        data: opts.data_dir.as_deref().unwrap_or_else(|| paths.data_dir()),
    };
    if let PluginsCli::Test {
        name,
        file,
        kind,
        filter,
        timeout_ms,
        json,
    } = command
    {
        let options = yinz_types::authoring::PluginTestOptions {
            kind: serde_json::from_value(serde_json::Value::String(kind))?,
            filter,
            timeout_ms,
        };
        if let Some(name) = name.as_deref() {
            let sdk_builtin = yinz_builtins::lookup(name)
                .is_some_and(|builtin| builtin.destination == Destination::Sdk);
            if !sdk_builtin
                || (options.kind == yinz_types::authoring::PluginTestKind::Unit
                    && !yinz_builtins::BUILTIN_PLUGIN_NAMES.contains(&name))
            {
                offline.guard_sdk_source(name, "test")?;
            }
        }
        if options.kind == yinz_types::authoring::PluginTestKind::Unit
            && let Some(name) = name.as_deref()
            && !yinz_runtime::consts::BUILTIN_PLUGIN_NAMES.contains(&name)
            && (name.starts_with("file:")
                || config
                    .as_ref()
                    .is_some_and(|c| c.plugins.aliases.contains_key(name)))
            && !offline
                .dir
                .as_deref()
                .is_some_and(|dir| yinz_server::plugin_testing::has_managed_target(dir, name))
        {
            offline.guard(name, "test")?;
        }
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let signals = [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM]
            .map(|signal| signal_hook::flag::register(signal, cancel.clone()))
            .into_iter()
            .collect::<std::io::Result<Vec<_>>>()?;
        let runners = yinz_server::plugin_testing::TestRunners {
            table: config.as_ref().map(|config| &config.plugin_runners),
            config_error: config_error.as_deref(),
        };
        let report = match (name, file) {
            (_, Some(path)) => runners.run(
                &opts
                    .data_dir
                    .clone()
                    .unwrap_or_else(|| paths.data_dir().to_path_buf()),
                &path,
                &options,
                None,
                &cancel,
            )?,
            (Some(name), None) => {
                let directory = plugin_dir().ok();
                let directory = directory.as_deref().unwrap_or(std::path::Path::new(""));
                runners.run_named(
                    &opts
                        .data_dir
                        .clone()
                        .unwrap_or_else(|| paths.data_dir().to_path_buf()),
                    directory,
                    &name,
                    &options,
                    None,
                    &cancel,
                )?
            },
            _ => anyhow::bail!("give a plugin name or --file"),
        };
        for signal in signals {
            signal_hook::low_level::unregister(signal);
        }
        if json {
            println!("{}", serde_json::to_string(&report)?);
        } else {
            for test in &report.tests {
                println!("{} {} ({}ms)", test.status, test.name, test.duration_ms);
                if let Some(error) = &test.error {
                    eprintln!("{error}\n{}", test.output);
                }
            }
        }
        if !report.passed() {
            anyhow::bail!("plugin tests failed");
        }
        return Ok(());
    }
    use yinz_types::cli::PluginOperation;
    let lifecycle = match &command {
        PluginsCli::Start {
            name,
            configuration_json,
            json,
        } => Some((
            PluginOperation::Start,
            Some(name.as_str()),
            configuration_json.as_deref(),
            *json,
        )),
        PluginsCli::Reload {
            name,
            configuration_json,
            json,
            ..
        } => Some((
            PluginOperation::Reload,
            Some(name.as_str()),
            configuration_json.as_deref(),
            *json,
        )),
        PluginsCli::Stop {
            name,
            configuration_json,
            json,
        } => Some((
            PluginOperation::Stop,
            Some(name.as_str()),
            configuration_json.as_deref(),
            *json,
        )),
        PluginsCli::List {
            running: true,
            json,
        } => Some((PluginOperation::List, None, None, *json)),
        _ => None,
    };
    if let Some((operation, target, configuration, json)) = lifecycle {
        let (session, caller) =
            resolve_session_for_command(paths, opts.session.clone(), "manage plugins in");
        let result = plugin_lifecycle_request(
            operation,
            target,
            configuration,
            config.as_ref(),
            plugin_dir().ok().as_deref(),
            caller,
        )
        .and_then(|request| {
            yinz_client::store_client::plugin_request(
                &yinz_client::session_target::SessionTarget::local(paths, &session),
                request,
            )
        });
        if json {
            match &result {
                Ok(response) => println!("{}", serde_json::to_string(response)?),
                Err(error) => println!("{}", serde_json::json!({"error": format!("{error:#}")})),
            }
        } else if let Ok(response) = &result {
            for plugin in &response.plugins {
                println!("{}", plugin_list_row(plugin)?);
            }
        }
        result?;
        return Ok(());
    }
    let update_repositories = matches!(command, PluginsCli::Update { .. });
    let repository_status = matches!(command, PluginsCli::Status { .. });
    match command {
        PluginsCli::Install { aliases }
        | PluginsCli::Update { aliases }
        | PluginsCli::Status { aliases } => {
            use yinz_types::input::layout::RunPluginLocation;
            let config = config
                .as_ref()
                .context("repository commands require configuration")?;
            let repositories = config
                .plugins
                .aliases
                .iter()
                .filter_map(|(name, plugin)| match &plugin.location {
                    RunPluginLocation::Git(source) => Some((name, source)),
                    _ => None,
                })
                .collect::<std::collections::BTreeMap<_, _>>();
            let selected = if aliases.is_empty() {
                repositories.keys().map(|name| (*name).clone()).collect()
            } else {
                aliases
            };
            for name in &selected {
                if !repository_status && !repositories.contains_key(name) {
                    anyhow::bail!("{name} is not a configured repository plugin");
                }
            }
            let data_dir = opts
                .data_dir
                .clone()
                .unwrap_or_else(|| paths.data_dir().to_path_buf());
            let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let signals = if repository_status {
                Vec::new()
            } else {
                [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM]
                    .map(|signal| signal_hook::flag::register(signal, cancel.clone()))
                    .into_iter()
                    .collect::<std::io::Result<Vec<_>>>()?
            };
            let result = (|| -> anyhow::Result<()> {
                let mut completed = std::collections::BTreeSet::new();
                let mut inspector = None;
                for name in selected {
                    if repository_status && !repositories.contains_key(&name) {
                        print_plugin_status(
                            paths,
                            opts,
                            &name,
                            config,
                            offline.dir.as_deref(),
                            &mut inspector,
                        )?;
                        continue;
                    }
                    let source = repositories[&name];
                    if !repository_status
                        && completed.insert((source.repo.clone(), source.revision.clone()))
                    {
                        let entries = repositories
                            .values()
                            .filter(|other| {
                                other.repo == source.repo && other.revision == source.revision
                            })
                            .map(|other| (*other).clone())
                            .collect::<Vec<_>>();
                        yinz_server::plugin_authoring::git::install(
                            &data_dir,
                            source,
                            &entries,
                            update_repositories,
                            &cancel,
                        )?;
                    }
                    let installed = yinz_server::plugin_authoring::git::status(&data_dir, source)?;
                    let selector = source
                        .revision
                        .as_ref()
                        .map(|value| {
                            let (key, value) = value.property();
                            format!("{key}={value}")
                        })
                        .unwrap_or_else(|| {
                            if source.is_local() {
                                "local".into()
                            } else {
                                "default branch".into()
                            }
                        });
                    let revision = installed
                        .as_ref()
                        .map(|value| value.commit.as_deref().unwrap_or("user-managed"))
                        .unwrap_or("not installed");
                    println!(
                        "{name}: {} ({selector}), entrypoint={}, revision={revision}",
                        source.repo,
                        source.entrypoint.display()
                    );
                }
                Ok(())
            })();
            for signal in signals {
                signal_hook::low_level::unregister(signal);
            }
            result
        },
        PluginsCli::Test { .. } => unreachable!("tests return above"),
        PluginsCli::Docs { section } => {
            let content = match section.as_str() {
                "index" => "guide: manifests, permissions and complete Rust clock files\nrunners: plugin_runners registration and no-SDK walkthrough\nsdk: Rust SDK, session-free Harness and Steel Scheme reference\nprotocol: v1 frames, commands and events\ntesting: unit and session tests\nrepositories: Git repository plugins",
                "guide" => concat!(
                    include_str!("../docs/PLUGINS.md"),
                    "\n\nClock example:\n\n", include_str!("../example-plugins/clock.scm"),
                    "\n\nPermission and command example:\n\n", include_str!("../example-plugins/capabilities.scm"),
                    "\n\n## Rust clock files\n",
                    "\n### plugin.kdl\n\n```kdl\n", include_str!("../example-plugins/rust-clock/plugin.kdl"), "```\n",
                    "\n### Cargo.toml\n\n```toml\n", include_str!("../example-plugins/rust-clock/Cargo.toml"), "```\n",
                    "\n### src/main.rs\n\n```rust\n", include_str!("../example-plugins/rust-clock/src/main.rs"), "```\n",
                    "\n### src/unit/clock.rs\n\n```rust\n", include_str!("../example-plugins/rust-clock/src/unit/clock.rs"), "```\n",
                ),
                "runners" => include_str!("../docs/PLUGIN_RUNNERS.md"),
                "repositories" => include_str!("../docs/GIT_PLUGINS.md"),
                "sdk" => include_str!("../docs/PLUGIN_SDK.md"),
                "protocol" => include_str!("../docs/PLUGIN_PROTOCOL.md"),
                "testing" => include_str!("../docs/PLUGIN_TESTING.md"),
                _ => anyhow::bail!("unknown docs section; use index, guide, runners, sdk, protocol, testing or repositories"),
            };
            println!(
                "{}",
                serde_json::json!({"section":section,"content":content})
            );
            Ok(())
        },
        PluginsCli::List { .. } => {
            fn sources(root: &Path, paths: &mut Vec<PathBuf>) -> anyhow::Result<()> {
                if !root.exists() {
                    return Ok(());
                }
                for entry in std::fs::read_dir(root)? {
                    let entry = entry?;
                    let kind = entry.file_type()?;
                    if kind.is_dir() {
                        sources(&entry.path(), paths)?;
                    } else if kind.is_file()
                        && (yinz_server::plugin_authoring::authoring::is_script_plugin(
                            &entry.path(),
                        ) || manifest::explicit(&entry.path()))
                    {
                        paths.push(entry.path());
                    }
                }
                Ok(())
            }
            let directory = offline.dir.as_deref();
            let mut files = Vec::new();
            if let Some(directory) = directory {
                sources(directory, &mut files)?;
            }
            files.sort();
            let manifests = files
                .iter()
                .filter(|path| manifest::explicit(path))
                .map(|path| match manifest::declaration(path, None) {
                    Ok(runner) => serde_json::json!({"path":path,"runner":runner}),
                    Err(error) => {
                        let diagnostic =
                            manifest::file_diagnostic(&error).unwrap_or_else(|| error.to_string());
                        serde_json::json!({"path":path,"diagnostic":diagnostic})
                    },
                })
                .collect::<Vec<_>>();
            let builtins: Vec<_> = yinz_builtins::registrations()
                .map(builtin_declaration)
                .collect();
            println!(
                "{}",
                serde_json::json!({"directory":directory,"files":files,"manifests":manifests,"builtins":builtins})
            );
            Ok(())
        },
        PluginsCli::Edit { name, file } => {
            offline.guard(&name, "edit")?;
            let edits: Vec<yinz_server::plugin_authoring::authoring::edits::EditPair> =
                serde_json::from_str(&read_source(Some(&file))?)?;
            let written = yinz_server::plugin_authoring::edit(
                &plugin_dir()?,
                &name,
                &edits,
                paths.cache_dir(),
            )?;
            println!(
                "{}",
                serde_json::json!({"path":written.path,"backup":written.replaced})
            );
            Ok(())
        },
        PluginsCli::Dir => {
            println!("{}", plugin_dir()?.display());
            Ok(())
        },
        PluginsCli::Write {
            name,
            file,
            overwrite,
            no_check,
        } => {
            offline.guard(&name, "write")?;
            let source = read_source(file.as_deref())?;
            let written = yinz_server::plugin_authoring::write(
                &plugin_dir()?,
                &name,
                &source,
                overwrite,
                !no_check,
                paths.cache_dir(),
            )?;
            println!("{}", written.path.display());
            if let Some(replaced) = written.replaced {
                eprintln!("kept the version it replaced as {}", replaced.display());
            }
            // On stderr, and after the path: the path is the answer a script reads, and a
            // warning is for the person watching. Never a refusal - see `plugin_authoring::lint`.
            // The write already checked syntax, so only the warnings are wanted here.
            print_plugin_findings(
                &yinz_server::plugin_authoring::check_source(
                    &written.path,
                    &source,
                    yinz_types::authoring::PluginCheckMode::Syntax,
                    paths.cache_dir(),
                )
                .warnings,
            );
            Ok(())
        },
        PluginsCli::Check {
            name,
            file,
            json,
            handshake,
        } => {
            if offline.check(name.as_deref(), file.as_deref(), json, handshake)? {
                return Ok(());
            }
            if file.is_none()
                && let Some(yinz_types::input::layout::RunPluginLocation::Git(source)) = name
                    .as_ref()
                    .and_then(|name| config.as_ref()?.plugins.aliases.get(name))
                    .map(|plugin| &plugin.location)
            {
                let data_dir = opts
                    .data_dir
                    .clone()
                    .unwrap_or_else(|| paths.data_dir().to_path_buf());
                let installed = yinz_server::plugin_authoring::git::status(&data_dir, source)?
                    .context("repository is not installed; use plugins install")?;
                let report = yinz_server::plugin_authoring::check_repository(&installed)?;
                if json {
                    println!("{}", serde_json::to_string(&report)?);
                }
                if !report.diagnostics.is_empty() {
                    anyhow::bail!("{}", report.diagnostics.join("\n"));
                }
                if !json {
                    println!("{} checks successfully", installed.entrypoint.display());
                    print_plugin_pane(&report);
                    print_plugin_findings(&report.warnings);
                }
                return Ok(());
            }

            let path = match (name, file) {
                (_, Some(file)) => file,
                (Some(name), None) => {
                    if let Some(plugin) = config
                        .as_ref()
                        .and_then(|config| config.plugins.aliases.get(&name))
                    {
                        if !matches!(
                            plugin.location,
                            yinz_types::input::layout::RunPluginLocation::File(_)
                        ) {
                            anyhow::bail!(
                                "source checking is unsupported for builtin alias {name:?}"
                            );
                        }
                        let plugin = yinz_config::plugins::PluginConfig::from_run_plugin(plugin)
                            .with_context(|| {
                                format!("source checking is unsupported for alias {name:?}; expected a Scheme file")
                            })?;
                        plugin.resolve_source(plugin_dir().ok().as_deref())?.0
                    } else if let Some(path) =
                        yinz_server::plugin_authoring::resolve_explicit_plugin_path(
                            &name,
                            &std::env::current_dir().context("resolve plugin working directory")?,
                        )?
                    {
                        path
                    } else {
                        yinz_server::plugin_authoring::authoring::resolve_plugin_file(
                            &plugin_dir()?,
                            &name,
                        )
                        .map_err(|e| anyhow::anyhow!(e))?
                    }
                },
                (None, None) => anyhow::bail!("give a plugin name, or --file"),
            };
            if json {
                let source = read_source(Some(&path))?;
                let report = yinz_server::plugin_authoring::check_source(
                    &path,
                    &source,
                    yinz_types::authoring::PluginCheckMode::Semantic,
                    paths.cache_dir(),
                );
                println!("{}", serde_json::to_string(&report)?);
                if !report.diagnostics.is_empty() {
                    anyhow::bail!("plugin checks failed");
                }
                return Ok(());
            }
            let report =
                yinz_server::plugin_authoring::check_plugin_report(&path, paths.cache_dir())?;
            println!("{} checks successfully", path.display());
            print_plugin_pane(&report);
            print_plugin_findings(&report.warnings);
            Ok(())
        },
        PluginsCli::Format { name, file, check } => {
            if let Some(name) = name.as_deref() {
                offline.guard(name, "format")?;
            }
            let path = match (name, file) {
                (_, Some(file)) => file,
                (Some(name), None) => {
                    yinz_server::plugin_authoring::authoring::resolve_plugin_file(
                        &plugin_dir()?,
                        &name,
                    )
                    .map_err(|e| anyhow::anyhow!(e))?
                },
                (None, None) => anyhow::bail!("give a plugin name, or --file"),
            };
            let warnings =
                yinz_server::plugin_authoring::format_file(&path, check, paths.cache_dir())?;
            println!("{} is formatted", path.display());
            print_plugin_findings(&warnings);
            Ok(())
        },
        PluginsCli::Start { .. } | PluginsCli::Reload { .. } | PluginsCli::Stop { .. } => {
            unreachable!("lifecycle commands return above")
        },
        PluginsCli::Log {
            name,
            lines,
            configuration_json,
            json,
        } => {
            let mut inspector = PluginInspector::select(paths, opts);
            let status = inspector.inspect(
                &name,
                configuration_json.as_deref(),
                config.as_ref(),
                offline.dir.as_deref(),
            );
            if json
                && let Err(error) = &status
                && error.is::<yinz_client::store_client::PluginRequestRejected>()
            {
                println!("{}", serde_json::json!({"error": format!("{error:#}")}));
            }
            let status = status?;
            let runtime = inspector.runtime(status.as_ref(), json, false);
            let output = plugin_log_output(
                &name,
                status.as_ref(),
                config.as_ref(),
                user_dir.as_deref(),
                site_dir.as_deref(),
                paths.log_file(),
                lines,
            )?;
            if json {
                let mut log =
                    serde_json::json!({"runtime":runtime,"historical":true,"output":output});
                if let Some(response) = &status {
                    log["plugins"] = serde_json::to_value(&response.plugins)?;
                }
                println!("{log}");
            } else {
                println!("{runtime}");
                if output.is_empty() {
                    println!("no log lines");
                } else {
                    println!("Historical log output:");
                    print!("{output}");
                }
            }
            Ok(())
        },
    }
}

fn plugin_search_dirs(
    search: &yinz_runtime::ConfigSearch,
    config: Option<&Config>,
    choice: Option<&yinz_runtime::session_checkpoint::NamedConfig>,
    config_dir: Option<&Path>,
) -> (Option<PathBuf>, Option<PathBuf>) {
    let configured = config.and_then(|config| config.options.user_plugin_dir.clone());
    let layers = choice
        .and_then(|choice| choice.session_layers())
        .or(config_dir);
    let site = choice
        .filter(|_| configured.is_none())
        .and_then(|choice| choice.site_dir());
    (
        search.user_plugin_dir_or_default(configured, layers.map(Path::to_owned)),
        yinz_runtime::home::get_user_plugin_dir(site.map(Path::to_owned)),
    )
}

fn plugin_id_target(target: &str) -> bool {
    target
        .strip_prefix("plugin_")
        .is_some_and(|id| id.parse::<u32>().is_ok())
}

fn builtin_target(target: &str, config: Option<&Config>) -> anyhow::Result<Option<String>> {
    use yinz_types::input::layout::RunPluginLocation;
    if let Some(alias) = config.and_then(|config| config.plugins.aliases.get(target)) {
        return Ok(match &alias.location {
            RunPluginLocation::Yinz(tag) => Some(tag.to_string()),
            _ => None,
        });
    }
    if target
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("yinz"))
    {
        let location = yinz_runtime::plugin_location::parse_plugin_location(target, None)?;
        if let RunPluginLocation::Yinz(tag) = location {
            return Ok(Some(tag.to_string()));
        }
    }
    Ok(yinz_builtins::lookup(target).map(|builtin| builtin.tag.to_owned()))
}

fn builtin_runner_kind(builtin: &Builtin) -> &'static str {
    match builtin.destination {
        Destination::Steel => "steel",
        Destination::Sdk => "sdk",
    }
}

fn builtin_declaration(builtin: &Builtin) -> serde_json::Value {
    serde_json::json!({
        "location": format!("yinz:{}", builtin.tag),
        "runner_kind": builtin_runner_kind(builtin),
    })
}

enum PluginInspector {
    Selected(
        yinz_client::session_target::SessionTarget,
        Option<TerminalId>,
    ),
    Unavailable {
        reason: String,
        reported: bool,
    },
}

impl PluginInspector {
    fn unavailable(reason: String) -> Self {
        Self::Unavailable {
            reason,
            reported: false,
        }
    }

    fn select(paths: &yinz_runtime::RuntimePaths, opts: &CliArgs) -> Self {
        let (requested, caller) = match yinz_process::pane_context::target(
            opts.session.clone().map(SessionName::new),
            paths.socket_dir(),
        ) {
            Ok(target) => target,
            Err(error) => return Self::unavailable(format!("{error:#}")),
        };
        let session = match requested {
            Some(session) => session,
            None => match get_sessions(paths) {
                Ok(sessions) => match sessions.as_slice() {
                    [(session, _)] => session.clone(),
                    [] => return Self::unavailable("no available session".into()),
                    _ => {
                        return Self::unavailable(
                            "multiple sessions available; pass --session NAME".into(),
                        )
                    },
                },
                Err(error) => {
                    return Self::unavailable(format!(
                        "could not discover sessions in {}: {}; check YINZ_SOCKET_DIR",
                        paths.socket_dir().display(),
                        std::io::Error::from(error)
                    ))
                },
            },
        };
        Self::Selected(
            yinz_client::session_target::SessionTarget::local(paths, &session),
            caller,
        )
    }

    fn inspect(
        &mut self,
        name: &str,
        configuration: Option<&str>,
        config: Option<&Config>,
        directory: Option<&Path>,
    ) -> anyhow::Result<Option<yinz_types::cli::PluginResponse>> {
        use yinz_client::store_client::{plugin_request, PluginRequestRejected};

        let Self::Selected(session, caller) = self else {
            return Ok(None);
        };
        let request = plugin_lifecycle_request(
            yinz_types::cli::PluginOperation::Inspect,
            Some(name),
            configuration,
            config,
            directory,
            *caller,
        )?;
        match plugin_request(session, request) {
            Ok(response) => Ok(Some(response)),
            Err(error) if error.is::<PluginRequestRejected>() => Err(error),
            Err(error) => {
                *self = Self::unavailable(format!("{error:#}"));
                Ok(None)
            },
        }
    }

    fn runtime(
        &mut self,
        response: Option<&yinz_types::cli::PluginResponse>,
        json: bool,
        repeat_reason: bool,
    ) -> String {
        let reason = match self {
            Self::Unavailable { reason, reported } if repeat_reason || !*reported => {
                *reported = true;
                Some(reason.as_str())
            },
            _ => None,
        };
        plugin_log_runtime(response, reason, json)
    }
}

fn print_plugin_status(
    paths: &yinz_runtime::RuntimePaths,
    opts: &CliArgs,
    name: &str,
    config: &Config,
    directory: Option<&Path>,
    inspector: &mut Option<PluginInspector>,
) -> anyhow::Result<()> {
    use anyhow::Context;

    let id = plugin_id_target(name);
    let tag = if id {
        None
    } else {
        builtin_target(name, Some(config))?
    };
    anyhow::ensure!(
        id || tag.is_some(),
        "{name} is not a configured repository plugin, known builtin, or plugin instance ID"
    );
    let inspector = inspector.get_or_insert_with(|| PluginInspector::select(paths, opts));
    let status = inspector.inspect(name, None, Some(config), directory)?;
    match status {
        Some(response) if !response.plugins.is_empty() => {
            for plugin in &response.plugins {
                println!("{}", plugin_list_row(plugin)?);
            }
        },
        status => {
            let runtime = inspector.runtime(status.as_ref(), false, id);
            if id {
                anyhow::bail!("{name}: {runtime}");
            }
            let tag = tag.context("missing builtin tag")?;
            let builtin = yinz_builtins::lookup(&tag)
                .with_context(|| format!("unknown local builtin yinz:{tag}; {runtime}"))?;
            println!(
                "yinz:{tag} declared runner: {} ({runtime})",
                builtin_runner_kind(builtin)
            );
        },
    }
    Ok(())
}

fn plugin_list_row(plugin: &yinz_types::cli::PluginStatus) -> anyhow::Result<String> {
    use anyhow::Context;

    let state = serde_json::to_value(plugin.state).context("serialize plugin state")?;
    let configuration =
        serde_json::to_string(&plugin.configuration).context("serialize plugin configuration")?;
    Ok(format!(
        "plugin_{} {} {} {configuration} pane: {}{}",
        plugin.id,
        state.as_str().unwrap_or_default(),
        plugin.location,
        plugin_pane_column(plugin.pane),
        plugin_runner_column(plugin, false)
    ))
}

fn plugin_log_runtime(
    status: Option<&yinz_types::cli::PluginResponse>,
    target_error: Option<&str>,
    json: bool,
) -> String {
    match status {
        Some(response) if response.plugins.is_empty() => "not loaded".to_owned(),
        Some(response) => response
            .plugins
            .iter()
            .map(|plugin| {
                format!(
                    "plugin_{}: {} (pane: {}){}",
                    plugin.id,
                    serde_json::to_value(plugin.state)
                        .unwrap_or_default()
                        .as_str()
                        .unwrap_or_default(),
                    plugin_pane_column(plugin.pane),
                    plugin_runner_column(plugin, json)
                )
            })
            .collect::<Vec<_>>()
            .join(", "),
        None => match target_error {
            Some(reason) => format!("runtime status unknown: {reason}"),
            None => "runtime status unknown".to_owned(),
        },
    }
}

fn plugin_log_output(
    name: &str,
    response: Option<&yinz_types::cli::PluginResponse>,
    config: Option<&Config>,
    user: Option<&Path>,
    site: Option<&Path>,
    log_file: &Path,
    lines: usize,
) -> anyhow::Result<String> {
    use anyhow::Context;
    use yinz_server::plugin_authoring::{log_target_tail, resolve_log_target, LogTarget};
    use yinz_types::input::layout::RunPluginLocation;
    let target = if let Some(status) = response.and_then(|response| response.plugins.first()) {
        // Status contains the published identity. The filesystem may have changed.
        let location = &status.location;
        if location.starts_with("file:") {
            anyhow::ensure!(
                location.starts_with("file:/"),
                "expected absolute plugin status URL"
            );
            let url = url::Url::parse(location).context("parse plugin status URL")?;
            anyhow::ensure!(
                url.query().is_none() && url.fragment().is_none(),
                "invalid plugin status URL"
            );
            LogTarget::File(
                url.to_file_path()
                    .map_err(|_| anyhow::anyhow!("invalid plugin status file URL"))?,
            )
        } else {
            match yinz_runtime::plugin_location::parse_plugin_location(location, None)
                .context("parse plugin status location")?
            {
                RunPluginLocation::Yinz(tag) => LogTarget::Builtin(tag.to_string()),
                RunPluginLocation::Git(repo) => LogTarget::Repository(repo.descriptor()),
                RunPluginLocation::File(_) => anyhow::bail!("expected absolute plugin status URL"),
            }
        }
    } else if plugin_id_target(name) {
        return Ok(String::new());
    } else if let Some(tag) = builtin_target(name, config)? {
        LogTarget::Builtin(tag)
    } else {
        let cwd = std::env::current_dir().context("resolve log working directory")?;
        let target = resolve_log_target(
            name,
            user,
            site,
            &config
                .map(|config| config.plugins.clone())
                .unwrap_or_default(),
            &cwd,
        )?;
        match target {
            LogTarget::Legacy(path)
                if path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .and_then(yinz_builtins::lookup)
                    .is_some() =>
            {
                LogTarget::File(yinz_runtime::common_path::source_path(&path, &cwd))
            },
            target => target,
        }
    };
    if log_file.exists() {
        log_target_tail(log_file, &target, lines)
    } else {
        Ok(String::new())
    }
}

fn plugin_lifecycle_request(
    operation: yinz_types::cli::PluginOperation,
    target: Option<&str>,
    configuration: Option<&str>,
    config: Option<&yinz_config::config::Config>,
    directory: Option<&Path>,
    caller: Option<TerminalId>,
) -> anyhow::Result<yinz_types::cli::PluginRequest> {
    use anyhow::Context;
    use yinz_types::input::layout::{RunPlugin, RunPluginLocation};
    let inspect = operation == yinz_types::cli::PluginOperation::Inspect;
    let fallback = if let Some(target) = target.filter(|target| !plugin_id_target(target)) {
        let cwd = std::env::current_dir().context("resolve plugin working directory")?;
        let mut run = if let Some(run) =
            config.and_then(|config| config.plugins.aliases.get(target))
        {
            let mut run = run.clone();
            if inspect && let RunPluginLocation::File(path) = &run.location {
                run.declared_path.get_or_insert_with(|| path.clone());
            }
            run
        } else if target.starts_with("file:") {
            yinz_runtime::plugin_location::run_plugin_from_url_with_cwd(target, Some(cwd.clone()))?
        } else if let Some(path) =
            yinz_server::plugin_authoring::resolve_explicit_plugin_path(target, &cwd)?
        {
            RunPlugin {
                location: RunPluginLocation::File(path),
                ..Default::default()
            }
        } else if target.contains(':') {
            RunPlugin {
                location: yinz_runtime::plugin_location::parse_plugin_location(
                    target,
                    Some(cwd.clone()),
                )?,
                ..Default::default()
            }
        } else if let Some(builtin) = yinz_builtins::lookup(target) {
            RunPlugin {
                location: RunPluginLocation::Yinz(yinz_types::data::PluginTag::new(builtin.tag)),
                ..Default::default()
            }
        } else {
            let path = yinz_server::plugin_authoring::authoring::resolve_plugin_file(
                directory.context("no plugin directory configured")?,
                target,
            )
            .map_err(anyhow::Error::msg)?;
            RunPlugin {
                location: RunPluginLocation::File(path),
                ..Default::default()
            }
        };
        if inspect {
            // Keep canonical Scheme keys when possible. Without a usable declaration
            // leave the native path intact so an encoding failure follows the normal
            // unavailable-Inspect path after configuration validation.
            if let RunPluginLocation::File(path) = &mut run.location
                && path.to_str().is_none()
                && let Some(declared) = &run.declared_path
                && declared.to_str().is_some()
            {
                path.clone_from(declared);
            }
            run = RunPlugin {
                location: run.location,
                declared_path: run.declared_path,
                relative_path: run.relative_path,
                ..Default::default()
            };
        }
        Some(run)
    } else {
        None
    };
    let mut candidates = vec![];
    if let Some(config) = config.filter(|_| !inspect) {
        for declaration in &config.background_plugins {
            let mut declaration = declaration.clone();
            declaration.populate_run_plugin_if_needed(&config.plugins);
            candidates.push(
                declaration
                    .get_run_plugin()
                    .context("unknown load_plugins alias")?,
            );
        }
    }
    Ok(yinz_types::cli::PluginRequest {
        operation,
        target: target.map(str::to_owned),
        configuration: configuration
            .map(serde_json::from_str)
            .transpose()
            .context("--configuration-json must be an object of string values")?,
        fallback,
        candidates,
        caller,
    })
}

fn plugin_runner_column(plugin: &yinz_types::cli::PluginStatus, json: bool) -> String {
    let mut column = String::new();
    if let Some(name) = &plugin.runner_name {
        column.push_str(&format!(" runner: {}", name.escape_debug()));
    }
    if let Some(version) = &plugin.runner_version {
        column.push_str(&format!(" version: {}", version.escape_debug()));
    }
    if let Some(protocol) = plugin.protocol_version {
        column.push_str(&format!(" protocol: {protocol}"));
    }
    // Keep the runtime string in log JSON stable for existing readers.
    if !json && plugin.state == yinz_types::cli::PluginState::Failed && !column.is_empty() {
        column.insert_str(0, " surviving copies:");
    }
    column
}

/// Whether a running instance has a pane; `None` while its declaration is still being read.
fn plugin_pane_column(pane: Option<bool>) -> &'static str {
    match pane {
        Some(true) => "yes",
        Some(false) => "no (headless)",
        None => "pending",
    }
}

/// The entry file's pane declaration, as the check read it.
fn print_plugin_pane(report: &yinz_types::authoring::PluginCheckReport) {
    if let Some(pane) = &report.pane {
        println!("pane: {pane}");
    }
}

/// What the source is going to do wrong at run time, on stderr, under whatever the command
/// printed. Compiling is the verdict; these are the traps a compile cannot see.
fn print_plugin_findings(findings: &[String]) {
    for finding in findings {
        eprintln!("warning: {finding}");
    }
}

pub(crate) fn read_source(file: Option<&Path>) -> anyhow::Result<String> {
    match file {
        Some(file) if file != Path::new("-") => std::fs::read_to_string(file)
            .map_err(|e| anyhow::anyhow!("failed to read {}: {e}", file.display())),
        _ => {
            use std::io::Read;
            let mut source = String::new();
            std::io::stdin()
                .read_to_string(&mut source)
                .map_err(|e| anyhow::anyhow!("failed to read the plugin source from stdin: {e}"))?;
            Ok(source)
        },
    }
}

#[cfg(test)]
#[path = "unit/plugin_lifecycle.rs"]
mod plugin_lifecycle_tests;

pub(crate) fn data(
    paths: &yinz_runtime::RuntimePaths,
    command: yinz_cli::args::Data,
    opts: &CliArgs,
) -> anyhow::Result<()> {
    use anyhow::Context;
    use yinz_cli::args::Data;
    use yinz_types::cli::DataRequest;
    let request = match command {
        Data::Catalog { namespace } => DataRequest::Catalog { namespace },
        Data::Apply { namespace, file } => DataRequest::Apply {
            namespace,
            mutations: serde_json::from_str(&read_source(Some(&file))?)
                .context("expected a Mutation JSON array")?,
        },
        command @ (Data::Fetch { .. } | Data::Count { .. }) => {
            let count = matches!(command, Data::Count { .. });
            let (Data::Fetch { namespace, file } | Data::Count { namespace, file }) = command
            else {
                unreachable!()
            };
            let mut request: yinz_types::plugin_data::FetchRequest =
                serde_json::from_str(&read_source(Some(&file))?)
                    .context("expected FetchRequest JSON")?;
            if request
                .namespace
                .as_ref()
                .is_some_and(|value| value != &namespace)
            {
                anyhow::bail!("--namespace conflicts with the request namespace");
            }
            request.namespace = Some(namespace);
            if count {
                DataRequest::Count(request)
            } else {
                DataRequest::Fetch(request)
            }
        },
    };
    let session = resolve_session_for_stream(paths, opts.session.clone(), "query data in");
    println!(
        "{}",
        yinz_client::store_client::data_request(
            &crate::remote_commands::target(paths, &session),
            request
        )?
    );
    Ok(())
}

/// Select the only active session after explicit and caller session selection.
pub(crate) fn resolve_session(
    active: ActiveSession,
) -> yinz_runtime::errors::prelude::Result<String> {
    use yinz_runtime::errors::prelude::*;

    match active {
        ActiveSession::One(name) => Some(name.into_string()),
        ActiveSession::None | ActiveSession::Many => None,
    }
    .context("no session selected; pass --session SESSION")
}

#[cfg(test)]
#[path = "unit/commands.rs"]
mod tests;
