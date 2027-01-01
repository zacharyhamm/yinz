//! Turning a `ClientInfo` into the first message we send the server.
//!
//! Both entry points — the interactive `start_client` and the detached
//! `start_server_detached` — have to answer the same questions before any
//! terminal work happens: where is the session socket, does a server already
//! exist or must we fork one, which layout applies, and what does the server
//! need to know about this client. They differ only in whether a controlling
//! terminal exists to report errors on, and in the window size they claim.

use crate::os_input_output::ClientOsApi;
use crate::terminal_escapes::ClientTeardown;
use crate::{ipc_pipe_for_session, spawn_server_failure_message, ClientInfo};
use std::path::{Path, PathBuf};
use yinz_cli::args::CliArgs;
use yinz_runtime::host_terminal_env::host_terminal_env_with_overrides;
use yinz_types::internal_ids::TabNumber;
use yinz_types::pane_size::Size;
use yinz_types::{envs::EnvironmentVariables, internal_ids::SessionName};
use {
    yinz_config::config::Config, yinz_ipc::ipc::ClientToServerMsg, yinz_types::data::LayoutInfo,
    yinz_types::data::LayoutMetadata, yinz_types::input::cli_assets::CliAssets,
    yinz_types::input::options::Options,
};

/// The window size reported to a server that no client is attached to yet.
/// A real size arrives with the first client that attaches.
const DETACHED_WINDOW_SIZE: Size = Size { cols: 50, rows: 50 };

/// Everything the two entry points share while working out their first
/// message to the server.
pub(crate) struct StartupContext<'a> {
    pub paths: &'a yinz_runtime::RuntimePaths,
    pub cli_args: &'a CliArgs,
    pub config_options: &'a Options,
    pub env: &'a EnvironmentVariables,
    /// The size to claim for the session's window.
    pub terminal_window_size: Size,
    /// How to hand the terminal back if startup fails. `None` when there is
    /// no controlling terminal to restore, i.e. the detached path.
    pub teardown: Option<ClientTeardown>,
}

impl<'a> StartupContext<'a> {
    /// Context for a client that owns a controlling terminal.
    pub fn attached(
        paths: &'a yinz_runtime::RuntimePaths,
        cli_args: &'a CliArgs,
        config_options: &'a Options,
        env: &'a EnvironmentVariables,
        terminal_window_size: Size,
        teardown: ClientTeardown,
    ) -> Self {
        Self {
            paths,
            cli_args,
            config_options,
            env,
            terminal_window_size,
            teardown: Some(teardown),
        }
    }

    /// Context for spawning a server with no client attached to it.
    pub fn detached(
        paths: &'a yinz_runtime::RuntimePaths,
        cli_args: &'a CliArgs,
        config_options: &'a Options,
        env: &'a EnvironmentVariables,
    ) -> Self {
        Self {
            paths,
            cli_args,
            config_options,
            env,
            terminal_window_size: DETACHED_WINDOW_SIZE,
            teardown: None,
        }
    }

    /// Pick the layout to start with: an explicit one if the caller has it,
    /// otherwise `--layout` from the CLI, otherwise the configured default.
    ///
    /// `options` supplies the layout dir and default layout. It is not always
    /// `self.config_options`: when attaching, the options resolved against
    /// the target session take precedence. Without a configured layout dir,
    /// names resolve in the config dir's, as they do for a new `yinz`.
    fn resolve_layout(
        &self,
        explicit: Option<LayoutInfo>,
        options: &Options,
    ) -> Option<LayoutInfo> {
        explicit.or_else(|| {
            // The server joins a relative path to its own layout dir, so send an absolute one.
            let layout_dir = options
                .layout_dir
                .clone()
                .or_else(|| {
                    yinz_config::config::session_layout_dir(
                        self.cli_args.config_dir.as_deref(),
                        self.paths.config(),
                    )
                })
                .map(|dir| dir.canonicalize().unwrap_or(dir));
            self.cli_args
                .layout
                .as_ref()
                .and_then(|l| {
                    yinz_config::layout::layout_info_from_cli(
                        &layout_dir,
                        &Some(l.clone()),
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                    )
                })
                .or_else(|| {
                    yinz_config::layout::layout_info_from_config(
                        &layout_dir,
                        &options.default_layout,
                    )
                })
        })
    }

    pub(crate) fn build_cli_assets(
        &self,
        options: &Options,
        layout: Option<LayoutInfo>,
        force_run_layout_commands: bool,
        cwd: Option<PathBuf>,
    ) -> CliAssets {
        self.build_cli_assets_with_config(options, layout, force_run_layout_commands, cwd, None)
    }

    fn build_cli_assets_with_config(
        &self,
        options: &Options,
        layout: Option<LayoutInfo>,
        force_run_layout_commands: bool,
        cwd: Option<PathBuf>,
        config: Option<&yinz_runtime::session_checkpoint::NamedConfig>,
    ) -> CliAssets {
        let (config_file_path, config_dir) = match config {
            Some(choice) => (
                choice.main.clone(),
                choice.layer_destination().map(Path::to_owned),
            ),
            None => (
                Config::config_file_path(
                    self.cli_args.config.as_deref(),
                    self.cli_args.config_dir.as_deref(),
                    self.paths.config(),
                ),
                self.cli_args.config_dir.clone(),
            ),
        };
        CliAssets {
            native_participant: None,
            native_remote: false,
            over_ssh: Some(false),
            over_quic: None,
            config_file_path,
            config_dir,
            should_ignore_config: self.cli_args.is_setup_clean(),
            configuration_options: Some(options.clone()),
            command_line_options: self.cli_args.options().map(Box::new),
            layout,
            terminal_window_size: self.terminal_window_size,
            data_dir: self.cli_args.data_dir.clone(),
            is_debug: self.cli_args.debug,
            max_panes: self.cli_args.max_panes,
            force_run_layout_commands,
            cwd,
            host_terminal_env: host_terminal_env_with_overrides(self.env),
            timezone: yinz_runtime::client_time::capture_timezone(),
            supports_session_requests: true,
            supports_session_management: true,
            supports_bookmark_manager: false,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
            supports_open_url: true,
            supports_pixel_motion: true,
            supports_in_place_update: true,
            supports_source_update: true,
            native_update: None,
            native_resume: None,
            native_promotion: None,
            checked_native_layout: false,
            retains_source_on_switch: false,
            defer_cli_switch: false,
            creates_detached: false,
            update_target: None,
            update_source_session: None,
            update_configuration: None,
            update_layout: None,
            update_themes: None,
            update_incarnation: None,
            update_resume: self.cli_args.update_resume.clone().zip(
                self.cli_args
                    .update_source_client
                    .map(yinz_types::data::ClientId::new),
            ),
        }
    }

    /// Fork the server process for a session that does not have one yet, and
    /// Does not return if the server cannot be spawned — there is no session
    /// to attach to.
    fn spawn_server(
        &self,
        os_input: &dyn ClientOsApi,
        ipc_pipe: &Path,
        session_name: &SessionName,
    ) {
        if let Err(e) = os_input.spawn_server(ipc_pipe, self.cli_args.debug, session_name, self.env)
        {
            ClientTeardown::exit_after_startup_error(
                self.teardown,
                format!("Error: {}", spawn_server_failure_message(&e)),
            );
        }
    }

    /// Build the message that opens the conversation with the server,
    /// spawning that server first when the session is a new one.
    ///
    /// `focus` is only meaningful when attaching to an existing session; the
    /// detached path passes `Default::default()`.
    pub fn first_message(
        &self,
        os_input: &mut Box<dyn ClientOsApi>,
        info: ClientInfo,
        focus: AttachFocus,
    ) -> (ClientToServerMsg, PathBuf) {
        match info {
            ClientInfo::Remote { name, socket, .. } => {
                os_input.update_session_name(name);
                (
                    ClientToServerMsg::AttachClient {
                        cli_assets: CliAssets {
                            terminal_window_size: self.terminal_window_size,
                            host_terminal_env: host_terminal_env_with_overrides(self.env),
                            timezone: yinz_runtime::client_time::capture_timezone(),
                            supports_session_requests: true,
                            supports_session_management: true,
                            supports_open_url: true,
                            supports_pixel_motion: true,
                            supports_in_place_update: true,
                            supports_source_update: true,
                            over_ssh: Some(true),
                            over_quic: Some(false),
                            update_target: None,
                            update_source_session: None,
                            update_configuration: None,
                            update_layout: None,
                            update_themes: None,
                            update_incarnation: None,
                            update_resume: self.cli_args.update_resume.clone().zip(
                                self.cli_args
                                    .update_source_client
                                    .map(yinz_types::data::ClientId::new),
                            ),
                            ..Default::default()
                        },
                        tab_number_to_focus: focus.tab_number,
                        pane_to_focus: focus.pane,
                    },
                    socket,
                )
            },
            ClientInfo::Attach(name, config_options) => {
                let ipc_pipe = ipc_pipe_for_session(self.paths, &name, self.teardown);
                os_input.update_session_name(name);

                // Attach uses the options carried on the variant rather than
                // self.config_options, since they were resolved against the
                // session being attached to.
                let layout = if let Some(layout_string) = &self.cli_args.layout_string {
                    Some(LayoutInfo::Stringified(layout_string.clone()))
                } else {
                    self.resolve_layout(None, &config_options)
                };
                let cli_assets = self.build_cli_assets(&config_options, layout, false, None);

                (
                    ClientToServerMsg::AttachClient {
                        cli_assets,
                        tab_number_to_focus: focus.tab_number,
                        pane_to_focus: focus.pane,
                    },
                    ipc_pipe,
                )
            },
            ClientInfo::RemoteWatch(target) => {
                os_input.update_session_name(target.name);
                (
                    ClientToServerMsg::AttachWatcherClient {
                        terminal_size: self.terminal_window_size,
                    },
                    target.socket,
                )
            },
            ClientInfo::Watch(name, _config_options) => {
                let ipc_pipe = ipc_pipe_for_session(self.paths, &name, self.teardown);
                os_input.update_session_name(name);

                (
                    ClientToServerMsg::AttachWatcherClient {
                        terminal_size: self.terminal_window_size,
                    },
                    ipc_pipe,
                )
            },
            ClientInfo::Resurrect(name, path_to_layout, force_run_commands, cwd) => {
                let cli_assets = self.build_cli_assets(
                    self.config_options,
                    Some(LayoutInfo::File(
                        path_to_layout.display().to_string(),
                        LayoutMetadata::default(),
                    )),
                    force_run_commands,
                    cwd,
                );

                let ipc_pipe = ipc_pipe_for_session(self.paths, &name, self.teardown);
                os_input.update_session_name(name.clone());
                self.spawn_server(&**os_input, &ipc_pipe, &name);

                (
                    ClientToServerMsg::FirstClientConnected { cli_assets },
                    ipc_pipe,
                )
            },
            ClientInfo::New(name, layout_info, layout_cwd) => {
                let cli_assets = self.build_cli_assets(
                    self.config_options,
                    self.resolve_layout(layout_info, self.config_options),
                    false,
                    layout_cwd,
                );

                let ipc_pipe = ipc_pipe_for_session(self.paths, &name, self.teardown);
                os_input.update_session_name(name.clone());
                self.spawn_server(&**os_input, &ipc_pipe, &name);

                (
                    ClientToServerMsg::FirstClientConnected { cli_assets },
                    ipc_pipe,
                )
            },
        }
    }
}

/// What the server should focus once this client attaches. Meaningless when
/// creating a session, so it defaults to "whatever the layout says".
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct AttachFocus {
    pub tab_number: Option<TabNumber>,
    pub pane: Option<yinz_types::pane_id::PaneId>,
}

/// Build the normal session handshake without acquiring a controlling terminal.
pub fn native_first_message(
    paths: &yinz_runtime::RuntimePaths,
    args: &CliArgs,
    options: &Options,
    env: &EnvironmentVariables,
    layout: Option<LayoutInfo>,
    resurrection: Option<(LayoutInfo, bool)>,
    named_config: Option<&yinz_runtime::session_checkpoint::NamedConfig>,
    size: Size,
    new_session: bool,
    graphical: bool,
    participant: bool,
    cwd: Option<PathBuf>,
) -> ClientToServerMsg {
    let mut context = StartupContext::detached(paths, args, options, env);
    context.terminal_window_size = size;
    let checked_native_layout = new_session && resurrection.is_none();
    let force = new_session && resurrection.as_ref().is_some_and(|(_, force)| *force);
    let mut cli_assets = context.build_cli_assets_with_config(
        options,
        resurrection.map(|(layout, _)| layout).or(layout),
        force,
        cwd,
        named_config,
    );
    // Native windows do not participate in replacement of a terminal-attached process. A local
    // graphical CLI window takes part through its own native revision instead (#257). Source
    // updates follow that participation (#259): the window serves the source participant
    // requests through its own installation and attests its running image, so it advertises
    // them exactly when it participates. Headless, forwarded and remote openings never do.
    cli_assets.supports_in_place_update = false;
    cli_assets.supports_source_update = participant;
    // The terminal client answers session requests by itself. A caller whose window answers them
    // sets this on the returned message.
    cli_assets.supports_session_requests = false;
    cli_assets.supports_session_management = false;
    cli_assets.supports_bookmark_manager = false;
    cli_assets.native_participant =
        participant.then_some(yinz_types::update_client::NATIVE_PARTICIPANT_REVISION);
    cli_assets.checked_native_layout = checked_native_layout;
    cli_assets.retains_source_on_switch = graphical;
    cli_assets.defer_cli_switch = !graphical;
    if new_session {
        ClientToServerMsg::FirstClientConnected { cli_assets }
    } else {
        ClientToServerMsg::AttachClient {
            cli_assets,
            tab_number_to_focus: None,
            pane_to_focus: None,
        }
    }
}
