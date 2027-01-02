#![forbid(unsafe_code)]

use std::io::Write;
use yinz_runtime::errors::prelude::*;
mod agent;
mod agent_hooks;
mod agent_report;
#[cfg(test)]
#[path = "unit/builtin_packaging/mod.rs"]
mod builtin_packaging;
mod builtin_sdk_runner;
mod commands;
#[cfg(all(test, target_os = "linux"))]
#[path = "unit/native_terminal/desktop_fixture.rs"]
mod desktop_fixture;
mod live_update;
#[cfg(feature = "native-terminal")]
mod native_remote;
mod portable_skills;
mod recovery;
mod remote_commands;
mod remote_relay;
mod remote_session;
mod remote_tunnel;
mod session_menu;
mod set_password;
#[cfg(test)]
mod tests;
mod update;
mod web_cli;

#[cfg(target_os = "windows")]
compile_error!("Yinz does not support Windows");

use yinz_runtime::logging::*;
use {
    yinz_cli::args::CliAction, yinz_cli::args::CliArgs, yinz_cli::args::Command,
    yinz_cli::args::Sessions, yinz_cli::setup::Setup, yinz_types::data::UnblockCondition,
};

fn release_channel(prerelease: bool) -> yinz_types::session_update::ReleaseChannel {
    if prerelease {
        yinz_types::session_update::ReleaseChannel::Prerelease
    } else {
        yinz_types::session_update::ReleaseChannel::Stable
    }
}

fn format_update_error(error: &anyhow::Error) -> String {
    format!("{error:#}").escape_debug().to_string()
}

fn main() {
    let process_started = std::time::Instant::now();
    let mut runner_args = std::env::args_os().skip(1);
    if runner_args.next().as_deref()
        == Some(std::ffi::OsStr::new(yinz_builtins::BUILTIN_SDK_RUNNER_ARG))
    {
        if let Err(error) = builtin_sdk_runner::run(runner_args) {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some(yinz_types::session_update::COORDINATOR_ARG) {
        let paths = &process_paths();
        start_logging(paths);
        let result = (|| {
            let args: Vec<_> = std::env::args_os().skip(2).collect();
            if let [socket, data_dir, operation, settle] = &args[..]
                && settle == yinz_types::session_update::SETTLE_ARG
            {
                return live_update::settle(
                    std::path::Path::new(socket),
                    std::path::Path::new(data_dir),
                    operation.to_str().context("invalid update operation id")?,
                );
            }
            let source_build = args.last().is_some_and(|arg| arg == "--source-build");
            let prerelease = args.last().is_some_and(|arg| arg == "--prerelease");
            let args = if source_build || prerelease {
                &args[..args.len() - 1]
            } else {
                &args[..]
            };
            let [socket, data_dir, operation] = args else {
                anyhow::bail!("invalid session update invocation");
            };
            live_update::coordinator_main(
                paths,
                std::path::Path::new(socket),
                std::path::Path::new(data_dir),
                operation.to_str().context("invalid update operation id")?,
                source_build,
                release_channel(prerelease),
            )
        })();
        if let Err(error) = result {
            eprintln!("Error: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(all(
        feature = "native-terminal",
        any(target_os = "linux", target_os = "macos")
    ))]
    if std::env::args().nth(1).as_deref() == Some(yinz_native_terminal::CLIPBOARD_READER_ARG) {
        // `<mode>` is the shipped entry; `<mode> 2` selects the correlated protocol.
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        let result = yinz_native_terminal::parse_reader_args(&args)
            .and_then(yinz_native_terminal::clipboard_reader_main);
        if let Err(error) = result {
            eprintln!("Error: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    // A window starts this for an app outside any pane. It forks, so it comes before anything that
    // starts a thread.
    #[cfg(all(feature = "native-terminal", target_os = "linux"))]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == yinz_native_terminal::DETACHED_APP_ARG)
    {
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        match yinz_native_terminal::detached_app_main(&args) {
            Ok(status) => std::process::exit(status),
            Err(error) => {
                eprintln!("Error: {error:#}");
                std::process::exit(1);
            },
        }
    }
    if std::env::args().nth(1).as_deref() == Some(yinz_types::update_client::RESUME_ARG) {
        let paths = &process_paths();
        start_logging(paths);
        let args: Vec<_> = std::env::args_os().skip(2).collect();
        #[cfg(feature = "native-terminal")]
        let native = Some(yinz_client::update::resume::NativeCallbacks {
            reopen: Box::new(|paths, claim| {
                yinz_native_terminal::reopen_native(paths, claim, native_remote::remote_hooks())
            }),
            admit: Box::new(|paths, input| {
                yinz_native_terminal::admit_native_input_with(
                    paths,
                    input,
                    native_remote::remote_hooks(),
                )
            }),
        });
        #[cfg(not(feature = "native-terminal"))]
        let native = None;
        let result =
            yinz_client::update::resume::entry(std::sync::Arc::new(paths.clone()), &args, native);
        match result {
            Ok(status) => std::process::exit(status),
            Err(error) => {
                eprintln!(
                    "{}",
                    yinz_client::update::resume::entry_failure_report(&error)
                );
                std::process::exit(1);
            },
        }
    }
    if std::env::args().nth(1).as_deref()
        == Some(yinz_types::update_client::NATIVE_INPUT_SUPPORT_ARG)
    {
        match yinz_client::update::resume::support_report(cfg!(feature = "native-terminal")) {
            Ok(report) => println!("{report}"),
            Err(error) => {
                eprintln!("Error: {error:#}");
                std::process::exit(1);
            },
        }
        return;
    }
    if std::env::args().nth(1).as_deref()
        == Some(yinz_types::update_client::NATIVE_CLIPBOARD_PUBLISHER_SUPPORT_ARG)
    {
        // Older Linux windows require this exact response before they restart.
        match yinz_client::update::resume::publisher_support_report(cfg!(all(
            feature = "native-terminal",
            target_os = "linux"
        ))) {
            Ok(report) => println!("{report}"),
            Err(error) => {
                eprintln!("Error: {error:#}");
                std::process::exit(1);
            },
        }
        return;
    }
    if std::env::args().nth(1).as_deref()
        == Some(yinz_types::update_client::NATIVE_REMOTE_TARGET_SUPPORT_ARG)
    {
        // Native builds admit a remote window's record and reattach through its host (#260).
        match yinz_client::update::resume::remote_target_support_report(cfg!(
            feature = "native-terminal"
        )) {
            Ok(report) => println!("{report}"),
            Err(error) => {
                eprintln!("Error: {error:#}");
                std::process::exit(1);
            },
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some(yinz_types::session_update::CAPABILITIES_ARG) {
        if let Err(error) = serde_json::to_writer(std::io::stdout(), &live_update::capabilities()) {
            eprintln!("Error: {error}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some(yinz_types::update_client::PARTICIPANT_ARG) {
        let paths = &process_paths();
        if let Err(error) = live_update::participant_main(paths) {
            eprintln!("Error: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some(yinz_config::project_config::bubblewrap::RUN_FLAG)
    {
        let args: Vec<String> = std::env::args().skip(2).collect();
        let result = (|| {
            let [root, separator, command @ ..] = args.as_slice() else {
                anyhow::bail!("invalid Bubblewrap invocation");
            };
            anyhow::ensure!(separator == "--", "missing Bubblewrap command separator");
            // The re-exec resolves its own paths, as the launch that prepared it did.
            let paths = yinz_runtime::RuntimePaths::from_process()?;
            yinz_config::project_config::bubblewrap::Environment::at_root(
                std::path::Path::new(root),
                &paths,
            )
            .run(command)
        })();
        if let Err(error) = result {
            eprintln!("Error: {error:#}");
        }
        std::process::exit(1);
    }
    if std::env::args().nth(1).as_deref() == Some("--agy-status") {
        use yinz_process::{claude_turn::agy, pty_host::remote::broker::PANE_TOKEN_ENV};
        let paths = process_paths();
        if let Some(route) = agy::status_route(
            paths.socket_dir(),
            std::env::var(PANE_TOKEN_ENV).ok(),
            std::env::var("YINZ_PANE_REF").ok(),
        ) && let Err(error) = agy::report_status(&paths, route, agent_hooks::agy_hooks_ready)
        {
            eprintln!("AGY --agy-status failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--claude-question") {
        if let Ok(reference) = std::env::var("YINZ_PANE_REF") {
            yinz_process::claude_turn::answer_question(&process_paths(), &reference).non_fatal();
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some(yinz_process::claude_turn::OBSERVER_FLAG) {
        if yinz_process::claude_turn::run(yinz_runtime::RuntimePaths::from_process).is_err() {
            std::process::exit(1);
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--plugin-test-server") {
        let paths = &process_paths();
        start_logging(paths);
        if let Err(error) =
            yinz_server::plugin_testing::init_server_ceiling(std::env::args().skip(3))
        {
            eprintln!("invalid test server permissions: {error}");
            std::process::exit(1);
        }
        let socket: std::path::PathBuf = std::env::args_os()
            .nth(2)
            .expect("test server socket")
            .into();
        let os = yinz_server_os::get_server_os_input().expect("test server OS");
        let owner_socket = socket.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let _ = std::io::stdin().read(&mut [0]);
            loop {
                if let Ok(stream) = yinz_ipc::consts::ipc_connect(&owner_socket) {
                    let _ = yinz_ipc::ipc::IpcSenderWithContext::<
                        yinz_ipc::ipc::ClientToServerMsg,
                    >::new(stream)
                    .send_client_msg(yinz_ipc::ipc::ClientToServerMsg::KillSession);
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        });
        yinz_server::start_server_impl(
            std::sync::Arc::new(paths.clone()),
            Some(commands::restored_agent_observer(&os)),
            Box::new(os),
            socket,
            true,
        );
        return;
    }
    // A pty-host supervisor is spawned once per pane, so it branches before the
    // logger, the cache-folder setup and the clap builder — none of which it
    // needs, and all of which it would otherwise pay for on every pane. It must
    // also close the descriptors it inherited from the server before anything
    // opens a new one, so it sets up its own logging afterwards.
    #[cfg(unix)]
    if let Some(label) = yinz_server::pty_host::pty_host_invocation() {
        yinz_server::pty_host::run_pty_host(label);
    }

    // A broker is reached over ssh, which runs a *login-less* command with a
    // minimal environment, so it branches here for the same reasons as the
    // supervisor. `ensure` must also keep stdout clean — its one JSON line is
    // the contract the connecting side parses.
    #[cfg(unix)]
    if let Some(mode) = yinz_server::pty_host::remote::broker::broker_invocation() {
        // The broker resolves this machine's paths from the environment ssh gave it.
        let paths = &process_paths();
        let result = match mode.as_str() {
            "ensure" => yinz_server::pty_host::remote::broker::ensure(paths),
            "serve" => yinz_server::pty_host::remote::broker::serve_forever(paths),
            "report" => {
                yinz_server::pty_host::remote::broker::report_agent_hook(process_started, paths)
            },
            other => Err(yinz_runtime::errors::prelude::anyhow!(
                "unknown --pty-broker mode {other:?}, expected 'ensure', 'serve' or 'report'"
            )),
        };
        match result {
            Ok(()) => std::process::exit(0),
            Err(e) => {
                eprintln!("Error: {e:#}");
                std::process::exit(1);
            },
        }
    }

    let mut opts =
        CliArgs::try_parse_invocation(std::env::args_os()).unwrap_or_else(|error| error.exit());
    // Resolved once, after argument parsing, so `--help` and `--version` need no paths.
    let mut resolved = process_paths();
    if let Some(selection) = &opts.named_native_startup {
        if opts.server.as_deref().and_then(std::path::Path::file_name)
            != Some(std::ffi::OsStr::new(&selection.name))
            || !selection.session_info_dir.is_absolute()
            || yinz_session::sessions::validate_session_name(&selection.name).is_err()
        {
            eprintln!("Invalid named native startup target");
            std::process::exit(2);
        }
        resolved = resolved.with_session_info_dir(selection.session_info_dir.clone());
    }
    let paths = &resolved;
    for session in [opts.session.as_deref(), update_session(&opts)]
        .into_iter()
        .flatten()
    {
        if let Err(message) = yinz_cli::args::validate_session_socket(session, paths) {
            let error = anyhow::Error::msg(message);
            if agent::report_rejection(&opts, &error) {
                std::process::exit(1);
            }
            eprintln!("error: invalid value '{session}' for '--session <SESSION>': {error}");
            std::process::exit(2);
        }
    }
    if let Err(error) = remote_commands::dispatch(paths, &mut opts) {
        if !agent::report_rejection(&opts, &error) {
            eprintln!("Error: {error:#}");
        }
        remote_commands::exit(1);
    }
    if let Some(Command::Update {
        prerelease,
        recover,
        resume_client,
        client,
        committed,
        rolled_back,
        session,
    }) = &opts.command
    {
        use live_update::Decision;
        let decided = committed
            .as_deref()
            .map(|operation| (operation, Decision::Commit))
            .or_else(|| {
                let operation = rolled_back.as_deref()?;
                Some((operation, Decision::RollBack))
            });
        let result = if let Some((operation, decision)) = decided {
            if opts.session.is_some() {
                Err(anyhow::anyhow!(
                    "--session cannot be used with --committed or --rolled-back"
                ))
            } else {
                update::settle(paths, opts.data_dir.as_deref(), operation, decision)
            }
        } else if *recover {
            match (opts.session.as_deref(), session.as_deref()) {
                (Some(before), Some(after)) if before != after => Err(anyhow::anyhow!(
                    "conflicting --session values {before} and {after}; specify one session to recover"
                )),
                (Some(name), _) | (_, Some(name)) => {
                    live_update::recover_session(paths, name, opts.data_dir.as_deref())
                },
                (None, None) => update::recover(paths, opts.data_dir.as_deref()),
            }
        } else {
            match (resume_client, client, session) {
                (Some(original), Some(current), Some(session)) => {
                    live_update::resume_client_update(
                        paths,
                        session,
                        opts.data_dir.as_deref(),
                        *original,
                        *current,
                    )
                },
                (None, None, None) => update::run(
                    paths,
                    opts.data_dir.as_deref(),
                    release_channel(*prerelease),
                ),
                _ => Err(anyhow::anyhow!(
                    "--resume-client, --client, and --session must be supplied together"
                )),
            }
        };
        if let Err(error) = result {
            eprintln!("Error: {}", format_update_error(&error));
            remote_commands::exit(1);
        }
        return;
    }
    if let Some(Command::RemoteSessions {
        check_names,
        recovery,
        dismiss_recovery,
        client_version,
        contract_version,
        bootstrap_version,
    }) = &opts.command
    {
        if let Err(error) = remote_session::list(
            paths,
            client_version,
            *contract_version,
            *bootstrap_version,
            *recovery,
            dismiss_recovery.as_deref(),
            check_names.as_deref(),
        ) {
            eprintln!("Error: {error:#}");
            remote_commands::exit(1);
        }
        return;
    }
    if let Some(Command::RemoteSession {
        client_version,
        contract_version,
        bootstrap_version,
        create,
        new,
        configuration_options,
        command_line_options,
        client_termios,
        terminal_window_size,
        session_name,
    }) = &opts.command
    {
        let result = remote_session::bootstrap(
            paths,
            session_name.as_deref(),
            *create,
            *new,
            client_version,
            *contract_version,
            *bootstrap_version,
            configuration_options.as_deref(),
            command_line_options.as_deref(),
            client_termios.as_deref(),
            terminal_window_size.as_deref(),
            &opts,
        );
        if let Err(error) = result {
            yinz_client::remote_failure::report_bootstrap_error(&error);
            remote_commands::exit(1);
        }
        return;
    }
    if let Some(Command::RemoteRelay {
        client_version,
        contract_version,
        bootstrap_version,
        client_fingerprint,
        keep_alive_ms,
        detached,
        session_name,
    }) = &opts.command
    {
        let request = remote_relay::Request {
            client_version,
            contract_version: *contract_version,
            bootstrap_version: *bootstrap_version,
            client_fingerprint,
            keep_alive_ms: keep_alive_ms.millis(),
            session_name,
        };
        let result = if *detached {
            remote_relay::serve(paths, &request)
        } else {
            remote_relay::launch(paths, &request)
        };
        if let Err(error) = result {
            yinz_client::remote_failure::report_bootstrap_error(&error);
            remote_commands::exit(1);
        }
        return;
    }
    if let Some(Command::RemoteTunnel {
        relay,
        relay_fingerprint,
        keep_alive_ms,
        socket,
    }) = &opts.command
    {
        if let Err(error) =
            remote_tunnel::run(*relay, relay_fingerprint, socket, keep_alive_ms.millis())
        {
            // Unlike `eprintln!`, this does not panic if the parent and its pipe are gone.
            let _ = writeln!(std::io::stderr(), "Error: {error:#}");
            remote_commands::exit(1);
        }
        return;
    }
    if let Some(Command::Action(action)) = &opts.command
        && matches!(action.as_ref(), CliAction::AgentReport { .. })
    {
        let started = if remote_commands::selected().is_some() {
            std::time::Instant::now()
        } else {
            process_started
        };
        let result = agent_report::run(
            paths,
            *action.clone(),
            opts.session.clone(),
            opts.data_dir.as_deref(),
            started,
        );
        // Errors are recorded without echoing hook input or other sensitive arguments.
        remote_commands::exit(if result.is_ok() { 0 } else { 1 });
    }
    if matches!(
        &opts.command,
        Some(Command::Agent(yinz_cli::args::Agent::CodexReport))
    ) {
        let result = std::env::current_exe()
            .context("find this yinz binary")
            .and_then(|binary| yinz_codex::report(&binary, &paths.agent_environment()));
        remote_commands::exit(if result.is_ok() { 0 } else { 1 });
    }
    if let Some(Command::Bubblewrap(yinz_cli::args::Bubblewrap::Prepare { project })) =
        &opts.command
    {
        let result = (|| {
            let project = project
                .clone()
                .map(Ok)
                .unwrap_or_else(std::env::current_dir)
                .context("resolve project")?;
            let config = opts
                .config_dir
                .clone()
                .or_else(|| paths.config().find_default_config_dir());
            let root = yinz_config::project_config::root(&project).map_err(anyhow::Error::msg)?;
            yinz_config::project_config::bubblewrap::Environment::for_project(&root, paths)?
                .prepare(config.as_deref())
        })();
        match result {
            Ok(()) => remote_commands::exit(0),
            Err(error) => {
                eprintln!("Error: {error:#}");
                remote_commands::exit(1);
            },
        }
    }
    let startup_kind = if opts.server.is_some() {
        Some("server")
    } else {
        match &opts.command {
            None | Some(Command::Options(_)) => Some("new"),
            Some(Command::Setup(setup)) if setup.clean => Some("new"),
            Some(Command::Sessions(Sessions::Attach { .. })) => Some("attach"),
            Some(Command::Sessions(Sessions::Watch { .. })) => Some("watch"),
            _ => None,
        }
    };
    let logger_started = std::time::Instant::now();
    start_logging(paths);
    if let Some(Command::Terminal(args)) = &opts.command {
        #[cfg(feature = "native-terminal")]
        let result =
            native_remote::run_cli(paths, args, &opts, |result| native_remote::finish(result));
        #[cfg(not(feature = "native-terminal"))]
        let result: anyhow::Result<()> = {
            let _ = args;
            Err(anyhow::anyhow!(
                "native terminal support is disabled; rebuild with --features native-terminal"
            ))
        };
        if let Err(error) = result {
            // A desktop launch has nowhere to show stderr; the client log keeps the cause.
            log::error!("yinz terminal failed: {error:#}");
            eprintln!("Error: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(Command::Open { command }) = &opts.command {
        match open_app(paths, command) {
            Ok(status) => std::process::exit(status),
            Err(error) => {
                log::error!("yinz open failed: {error:#}");
                eprintln!("Error: {error:#}");
                std::process::exit(1);
            },
        }
    }
    if let Some(kind) = startup_kind {
        use std::io::IsTerminal;
        log::info!(
            "startup trace: process kind={kind} ppid={} exe={:?} version={} debug={} term={:?} stdin_tty={} stdout_tty={} pre_logger_us={} logger_us={}",
            nix::unistd::getppid(),
            std::env::current_exe().ok(),
            yinz_runtime::consts::VERSION,
            cfg!(debug_assertions),
            std::env::var_os("TERM"),
            std::io::stdin().is_terminal(),
            std::io::stdout().is_terminal(),
            logger_started.duration_since(process_started).as_micros(),
            logger_started.elapsed().as_micros(),
        );
        startup_stage("cli.create_directories", || {
            paths.create_config_and_cache_folders()
        });
    } else {
        paths.create_config_and_cache_folders();
    }

    if let (Some(selection), Some(socket)) =
        (opts.named_native_startup.take(), opts.server.as_ref())
    {
        commands::start_server(
            paths,
            socket.clone(),
            opts.debug,
            opts.server_termios,
            Some(selection),
        );
        return;
    }

    if let Some(Command::Agent(command)) = opts.command.clone() {
        match agent::run(paths, command, &opts) {
            Ok(code) => remote_commands::exit(code),
            Err(error) => {
                eprintln!("Error: {error:#}");
                remote_commands::exit(1);
            },
        }
    }

    // Talks only to supervisor sockets, so it runs without any
    // client or server — the whole point is that it works when the session is
    // already gone.
    // `adopt` is the exception: unlike list/kill it has to reach a running
    // session, so it goes through the ordinary CLI-action path below rather than
    // exiting here.
    #[cfg(unix)]
    if let Some(Command::PtyHosts(pty_hosts)) = opts.command.clone()
        && !matches!(pty_hosts, yinz_cli::args::PtyHosts::Adopt { .. })
    {
        if let Err(e) = commands::pty_hosts(paths, pty_hosts) {
            eprintln!("Error: {e:#}");
            remote_commands::exit(1);
        }
        remote_commands::exit(0);
    }

    if let Some(Command::Web(yinz_cli::args::Web::Status { https_port })) = &opts.command {
        match web_cli::run(paths, &opts, *https_port) {
            Ok(code) => remote_commands::exit(code),
            Err(error) => {
                eprintln!("Error: {error:#}");
                remote_commands::exit(1);
            },
        }
    }

    // Local provisioning branches before attachment; no session or remote host is needed.
    if let Some(Command::SetPassword {
        password_stdin,
        clear,
        revoke_sessions,
    }) = opts.command
    {
        let data_dir = opts
            .data_dir
            .clone()
            .unwrap_or_else(|| paths.data_dir().to_path_buf());
        let status_guidance = web_cli::suggested_command(&opts, &data_dir, &["web", "status"]);
        if let Err(error) = set_password::run(
            &data_dir,
            password_stdin,
            clear,
            revoke_sessions,
            &status_guidance,
        ) {
            eprintln!("Error: {error:#}");
            remote_commands::exit(1);
        }
        remote_commands::exit(0);
    }

    if let Some(Command::Hooks(hooks)) = opts.command.clone() {
        if let Err(e) = agent_hooks::run(
            paths,
            hooks,
            &opts
                .data_dir
                .clone()
                .unwrap_or_else(|| paths.data_dir().to_path_buf()),
        ) {
            eprintln!("Error: {e:#}");
            remote_commands::exit(1);
        }
        remote_commands::exit(0);
    }

    if let Some(Command::Skills(command)) = opts.command.clone() {
        let data_dir = opts.data_dir.as_deref().unwrap_or(paths.data_dir());
        if let Err(error) = portable_skills::run(command, data_dir) {
            eprintln!("{error:#}");
            remote_commands::exit(1);
        }
        remote_commands::exit(0);
    }
    if let Some(Command::Data(command)) = opts.command.clone() {
        if let Err(error) = commands::data(paths, command, &opts) {
            eprintln!("{error:#}");
            remote_commands::exit(1);
        }
        remote_commands::exit(0);
    }

    // Plugin authoring: local file work, plus one action sent to a session for `reload`.
    if let Some(Command::Plugins(plugins)) = opts.command.clone() {
        if let Err(e) = commands::plugins(paths, plugins, &opts) {
            eprintln!("Error: {e:#}");
            remote_commands::exit(1);
        }
        remote_commands::exit(0);
    }

    // Only load for commands dispatched here. Client setup loads its own configuration.
    let needs_action_config = match &opts.command {
        Some(Command::Action(_) | Command::Subscribe(_) | Command::Events(_)) => true,
        Some(Command::Sessions(
            Sessions::Run { .. }
            | Sessions::Plugin { .. }
            | Sessions::Edit { .. }
            | Sessions::Pipe { .. },
        )) => true,
        #[cfg(unix)]
        Some(Command::PtyHosts(_)) => true,
        _ => false,
    };
    if needs_action_config {
        let config = if remote_commands::selected().is_some() {
            remote_commands::config().cloned()
        } else if matches!(opts.command.as_ref(), Some(Command::Action(action)) if matches!(action.as_ref(), CliAction::Reconfigure { .. }))
        {
            // Preflight the fragment without blocking on a non-regular saved input.
            // The server handles saved-layer errors for the target session.
            yinz_config::config::Config::load_saved(
                opts.config.as_deref(),
                opts.config_dir.as_deref(),
                paths.config(),
            )
            .ok()
        } else {
            yinz_cli::setup::load_config(&opts, paths).ok()
        };
        if let Some(Command::Action(cli_action)) = opts.command {
            commands::send_action_to_session(paths, *cli_action, opts.session, config);
            remote_commands::exit(0);
        }
        #[cfg(unix)]
        if let Some(Command::PtyHosts(pty_hosts)) = opts.command.clone() {
            commands::pty_host_adopt(paths, pty_hosts, opts.session, config);
            remote_commands::exit(0);
        }
        if let Some(Command::Subscribe(subscribe_cli)) = opts.command {
            commands::subscribe_to_session(paths, subscribe_cli, opts.session, config);
            remote_commands::exit(0);
        }
        if let Some(Command::Events(events_cli)) = opts.command {
            commands::stream_session_events(paths, events_cli, opts.session, config);
            remote_commands::exit(0);
        }
        if let Some(Command::Sessions(Sessions::Run {
            command,
            direction,
            cwd,
            floating,
            in_place,
            close_replaced_pane,
            name,
            close_on_exit,
            start_suspended,
            x,
            y,
            width,
            height,
            pinned,
            overlay,
            modal,
            stacked,
            blocking,
            block_until_exit_success,
            block_until_exit_failure,
            block_until_exit,
            near_current_pane,
            no_focus,
            borderless,
            tab_id,
        })) = opts.command
        {
            let skip_plugin_cache = false; // N/A for this action

            // Compute the unblock condition
            let unblock_condition = if block_until_exit_success {
                Some(UnblockCondition::OnExitSuccess)
            } else if block_until_exit_failure {
                Some(UnblockCondition::OnExitFailure)
            } else if block_until_exit {
                Some(UnblockCondition::OnAnyExit)
            } else {
                None
            };

            let command_cli_action = CliAction::NewPane {
                command,
                // Run on the selected session host; --remote-host independently selects
                // a pane host through `yinz action new-pane`.
                remote_host: None,

                plugin: None,
                direction,
                cwd,
                floating,
                in_place,
                close_replaced_pane,
                pane_id: None,
                name,
                close_on_exit,
                start_suspended,
                configuration: None,
                configuration_json: None,
                skip_plugin_cache,
                x,
                y,
                width,
                height,
                pinned,
                overlay,
                modal,
                stacked,
                blocking,
                block_until_exit_success: false,
                block_until_exit_failure: false,
                block_until_exit: false,
                unblock_condition,
                near_current_pane,
                no_focus,
                borderless,
                tab_id,
            };
            commands::send_action_to_session(paths, command_cli_action, opts.session, config);
            remote_commands::exit(0);
        }
        if let Some(Command::Sessions(Sessions::Plugin {
            url,
            floating,
            in_place,
            close_replaced_pane,
            configuration,
            configuration_json,
            skip_plugin_cache,
            x,
            y,
            width,
            height,
            pinned,
            overlay,
            modal,
            no_focus,
            borderless,
            tab_id,
        })) = opts.command
        {
            let cwd = None;
            let stacked = false;
            let blocking = false;
            let unblock_condition = None;
            let command_cli_action = CliAction::NewPane {
                command: vec![],
                remote_host: None,

                plugin: Some(url),
                direction: None,
                cwd,
                floating,
                in_place,
                close_replaced_pane,
                pane_id: None,
                name: None,
                close_on_exit: false,
                start_suspended: false,
                configuration,
                configuration_json,
                skip_plugin_cache,
                x,
                y,
                width,
                height,
                pinned,
                overlay,
                modal,
                stacked,
                blocking,
                block_until_exit_success: false,
                block_until_exit_failure: false,
                block_until_exit: false,
                unblock_condition,
                near_current_pane: false,
                no_focus,
                borderless,
                tab_id,
            };
            commands::send_action_to_session(paths, command_cli_action, opts.session, config);
            remote_commands::exit(0);
        }
        if let Some(Command::Sessions(Sessions::Edit {
            file,
            direction,
            line_number,
            floating,
            in_place,
            close_replaced_pane,
            cwd,
            x,
            y,
            width,
            height,
            pinned,
            overlay,
            modal,
            near_current_pane,
            no_focus,
            borderless,
            tab_id,
        })) = opts.command
        {
            let command_cli_action = CliAction::Edit {
                file,
                direction,
                line_number,
                floating,
                in_place,
                close_replaced_pane,
                cwd,
                x,
                y,
                width,
                height,
                pinned,
                overlay,
                modal,
                near_current_pane,
                no_focus,
                borderless,
                tab_id,
            };
            commands::send_action_to_session(paths, command_cli_action, opts.session, config);
            remote_commands::exit(0);
        }
        if let Some(Command::Sessions(Sessions::Pipe {
            focus_plugin,
            name,
            payload,
            args,
            plugin,
            plugin_configuration,
            configuration_json,
        })) = opts.command
        {
            let command_cli_action = CliAction::Pipe {
                focus_plugin,
                name,
                payload,
                args,
                plugin,
                plugin_configuration,
                configuration_json,

                force_launch_plugin: false,
                skip_plugin_cache: false,
                floating_plugin: None,
                in_place_plugin: None,
                plugin_cwd: None,
                plugin_title: None,
            };
            commands::send_action_to_session(paths, command_cli_action, opts.session, config);
            remote_commands::exit(0);
        }
    }

    if let Some(Command::Sessions(Sessions::ListSessions {
        no_formatting,
        short,
        exited,
        reverse,
    })) = opts.command
    {
        commands::list_sessions(paths, no_formatting, short, reverse, exited);
    } else if let Some(Command::Sessions(Sessions::ListAliases)) = opts.command {
        commands::list_aliases(paths, opts);
    } else if let Some(Command::Sessions(Sessions::Watch { ref session_name })) = opts.command {
        commands::watch_session(paths, session_name.clone(), opts);
    } else if let Some(Command::Sessions(Sessions::KillAllSessions { yes })) = opts.command {
        commands::kill_all_sessions(paths, yes);
    } else if let Some(Command::Sessions(Sessions::KillSession { ref target_session })) =
        opts.command
    {
        commands::kill_session(paths, target_session);
    } else if let Some(Command::Sessions(Sessions::DeleteAllSessions { yes, force })) = opts.command
    {
        commands::delete_all_sessions(paths, yes, force);
    } else if let Some(Command::Sessions(Sessions::DeleteSession {
        ref target_session,
        force,
    })) = opts.command
    {
        commands::delete_session(paths, target_session, force);
    } else if let Some(path) = opts.server {
        commands::start_server(paths, path, opts.debug, opts.server_termios, None);
    } else if opts.pty_host.is_some() {
        // Only reachable when `--pty-host` was not the first argument, so the
        // fast path in `main()` did not catch it. There is no control channel on
        // fd 3 in that case; say so rather than blocking on a read forever.
        eprintln!(
            "--pty-host is an internal flag: yinz spawns pane supervisors itself. \
             There is nothing to run by hand."
        );
        remote_commands::exit(1);
    } else if opts.layout.is_some() || opts.layout_string.is_some() {
        if opts.session.is_some() || yinz_process::pane_context::inside_pane() {
            let (config, options) = Setup::for_layout_action(&opts, paths);
            let new_layout_cli_action = CliAction::NewTab {
                layout: opts.layout.clone(),
                layout_string: opts.layout_string.clone(),
                layout_dir: options.as_ref().and_then(|o| o.layout_dir.clone()),
                name: None,
                cwd: options.as_ref().and_then(|o| o.default_cwd.clone()),
                initial_command: vec![],
                initial_plugin: None,
                close_on_exit: Default::default(),
                start_suspended: Default::default(),
                block_until_exit_success: false,
                block_until_exit_failure: false,
                block_until_exit: false,
                no_focus: false,
            };
            commands::send_action_to_session(
                paths,
                new_layout_cli_action,
                opts.session.clone(),
                config,
            );
        } else {
            commands::start_client(paths, opts);
        }
    } else if let Some(layout_for_new_session) = &opts.new_session_with_layout {
        let mut opts = opts.clone();
        opts.new_session_with_layout = None;
        opts.layout = Some(layout_for_new_session.clone());
        commands::start_client(paths, opts);
    } else {
        commands::start_client(paths, opts);
    }
}

/// Run an app on a display of its own, and return its exit status.
#[cfg(all(target_os = "linux", feature = "native-terminal"))]
fn open_app(
    paths: &yinz_runtime::RuntimePaths,
    command: &[std::ffi::OsString],
) -> anyhow::Result<i32> {
    let (command, args) = command.split_first().context("name an app to open")?;
    let reference = std::env::var(yinz_process::pty_host::PANE_REF_ENV_KEY);
    if reference.is_err() {
        log::info!("no window can show the app, because it does not run in a detachable Yinz pane");
    }
    let sockets = paths.app_socket_dir();
    yinz_display::run(&yinz_display::Launch {
        command,
        args,
        sockets: paths.tmp_dir(),
        keymaps: paths.keymap_dir(),
        pane: reference
            .as_deref()
            .ok()
            .map(|reference| yinz_display::Pane {
                reference,
                sockets: &sockets,
            }),
        clipboard: paths.wayland_display(),
    })
}

#[cfg(not(all(target_os = "linux", feature = "native-terminal")))]
fn open_app(_: &yinz_runtime::RuntimePaths, _: &[std::ffi::OsString]) -> anyhow::Result<i32> {
    anyhow::bail!(if cfg!(target_os = "linux") {
        "yinz open is disabled in this build; rebuild with --features native-terminal"
    } else {
        "yinz open needs Linux, because its apps use Wayland"
    })
}

fn start_logging(paths: &yinz_runtime::RuntimePaths) {
    if let Err(error) = configure_logger(paths) {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    }
}

/// This process's paths, from its environment and platform directories. A process that cannot
/// determine them (no home directory and no `YINZ_SOCKET_DIR`) exits with the reason.
fn process_paths() -> yinz_runtime::RuntimePaths {
    yinz_runtime::RuntimePaths::from_process().unwrap_or_else(|error| {
        eprintln!("Error: {error:#}");
        std::process::exit(1);
    })
}

/// The session `yinz update --session` names, checked like `--session` itself.
fn update_session(opts: &CliArgs) -> Option<&str> {
    match &opts.command {
        Some(Command::Update { session, .. }) => session.as_deref(),
        _ => None,
    }
}
