use crate::args::{CliArgs, Command};
use clap::{Args, CommandFactory};
use clap_complete::Shell;
use log::info;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process,
};
use yinz_config::assets::*;
use yinz_config::config::{Config, ConfigError};
use yinz_config::consts::FEATURES;
use yinz_runtime::consts::VERSION;
use yinz_runtime::errors::prelude::*;
use yinz_runtime::home::*;
use yinz_runtime::logging::startup_stage;
use yinz_runtime::{ConfigSearch, RuntimePaths};
use yinz_types::data::LayoutInfo;
use yinz_types::input::options::Options;

const CONFIG_NAME: &str = "config.kdl";
static ARROW_SEPARATOR: &str = "";

pub fn dump_asset(asset: &[u8]) -> std::io::Result<()> {
    std::io::stdout().write_all(asset)?;
    Ok(())
}

pub const FISH_EXTRA_COMPLETION: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/",
    "assets/completions/comp.fish"
));

pub const BASH_EXTRA_COMPLETION: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/",
    "assets/completions/comp.bash"
));

pub const ZSH_EXTRA_COMPLETION: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/",
    "assets/completions/comp.zsh"
));

pub const BASH_AUTO_START_SCRIPT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/",
    "assets/shell/auto-start.bash"
));

pub const FISH_AUTO_START_SCRIPT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/",
    "assets/shell/auto-start.fish"
));

pub const ZSH_AUTO_START_SCRIPT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/",
    "assets/shell/auto-start.zsh"
));

pub fn dump_default_config() -> std::io::Result<()> {
    dump_asset(DEFAULT_CONFIG)
}

pub fn dump_specified_layout(layout: &str, search: &ConfigSearch) -> std::io::Result<()> {
    match layout {
        "strider" => dump_asset(STRIDER_LAYOUT),
        "default" => dump_asset(DEFAULT_LAYOUT),
        "compact" => dump_asset(COMPACT_BAR_LAYOUT),
        "disable-status" => dump_asset(NO_STATUS_LAYOUT),
        "classic" => dump_asset(CLASSIC_LAYOUT),
        custom => {
            info!("Dump {custom} layout");
            let custom = add_layout_ext(custom);
            let home = search.default_layout_dir();
            let path = home.map(|h| h.join(&custom));
            let layout_exists = path.as_ref().map(|p| p.exists()).unwrap_or_default();

            match (path, layout_exists) {
                (Some(path), true) => {
                    let content = fs::read_to_string(path)?;
                    std::io::stdout().write_all(content.as_bytes())
                },
                _ => {
                    log::error!("No layout named {custom} found");
                    Ok(())
                },
            }
        },
    }
}

pub fn dump_specified_swap_layout(swap_layout: &str) -> std::io::Result<()> {
    match swap_layout {
        "strider" => dump_asset(STRIDER_SWAP_LAYOUT),
        "default" => dump_asset(DEFAULT_SWAP_LAYOUT),
        "compact" => dump_asset(COMPACT_BAR_SWAP_LAYOUT),
        "classic" => dump_asset(CLASSIC_SWAP_LAYOUT),
        not_found => Err(std::io::Error::other(format!(
            "Swap Layout not found for: {}",
            not_found
        ))),
    }
}

/// Shells for which Yinz ships completions. Clap uses the same list for
/// validation, help and completion of the shell argument itself.
#[derive(Debug, Clone, Copy, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompletionShell {
    Bash,
    Elvish,
    Fish,
    Zsh,
}

#[derive(Debug, Default, Clone, Args, Serialize, Deserialize)]
pub struct Setup {
    /// Dump the default configuration file to stdout
    #[clap(long, value_parser)]
    pub dump_config: bool,

    /// Disables loading of configuration file at default location,
    /// loads the defaults that yinz ships with
    #[clap(long, value_parser)]
    pub clean: bool,

    /// Checks the configuration of yinz and displays
    /// currently used directories
    #[clap(long, value_parser)]
    pub check: bool,

    /// Dump specified layout to stdout
    #[clap(long, value_parser)]
    pub dump_layout: Option<String>,

    /// Dump the specified swap layout file to stdout
    #[clap(long, value_parser)]
    pub dump_swap_layout: Option<String>,

    /// Generates completion for the specified shell
    #[clap(long, value_name = "SHELL", value_enum, ignore_case = true)]
    pub generate_completion: Option<CompletionShell>,

    /// Generates auto-start script for the specified shell
    #[clap(long, value_name = "SHELL", value_parser)]
    pub generate_auto_start: Option<String>,
}
/// Load the configuration `args` select; without `--config-dir`, `paths`' search finds the
/// config dir. Every loader here takes the process's paths the same way.
pub fn load_config(args: &CliArgs, paths: &RuntimePaths) -> Result<Config, ConfigError> {
    load_config_with(args, Config::load, paths.config())
}

fn load_config_with(
    args: &CliArgs,
    load: impl FnOnce(Option<&Path>, Option<&Path>, bool, &ConfigSearch) -> Result<Config, ConfigError>,
    search: &ConfigSearch,
) -> Result<Config, ConfigError> {
    load(
        args.config.as_deref(),
        args.config_dir.as_deref(),
        args.is_setup_clean(),
        search,
    )
}

fn theme_loader(
    checked: bool,
) -> impl Fn(&mut Config, Option<Options>, Option<PathBuf>, &ConfigSearch) -> Result<Options, ConfigError>
{
    if checked {
        yinz_config::config::apply_checked_themes
    } else {
        yinz_config::config::apply_themes
    }
}

type ConnectionConfig = (Config, Option<LayoutInfo>, Options, Config, Options);

impl Setup {
    /// Load terminal configuration and CLI overrides without reading a session layout.
    pub fn config_without_layout(
        cli_args: &CliArgs,
        paths: &RuntimePaths,
    ) -> Result<(Config, Options), ConfigError> {
        Self::config_without_layout_with(cli_args, false, paths, Config::load)
    }

    /// Load native window settings through checked file reads without applying a session layout.
    pub fn native_window_config(
        cli_args: &CliArgs,
        paths: &RuntimePaths,
    ) -> Result<(Config, Options), ConfigError> {
        Self::config_without_layout_with(cli_args, true, paths, Config::load_checked)
    }

    /// Reload a running window without silently dropping invalid layers.
    pub fn reload_native_window_config(
        cli_args: &CliArgs,
        paths: &RuntimePaths,
    ) -> Result<(Config, Options), ConfigError> {
        Self::config_without_layout_with(cli_args, true, paths, Config::reload_window)
    }

    fn config_without_layout_with(
        cli_args: &CliArgs,
        checked: bool,
        paths: &RuntimePaths,
        load: impl FnOnce(
            Option<&Path>,
            Option<&Path>,
            bool,
            &ConfigSearch,
        ) -> Result<Config, ConfigError>,
    ) -> Result<(Config, Options), ConfigError> {
        let mut config = load_config_with(cli_args, load, paths.config())?;
        let options = theme_loader(checked)(
            &mut config,
            cli_args.options(),
            cli_args.config_dir.clone(),
            paths.config(),
        )?;
        Ok((config, options))
    }

    /// Entrypoint from main
    /// Merges options from the config file and the command line options
    /// into `[Options]`, the command line options superseding the layout
    /// file options, superseding the config file options:
    /// 1. command line options (`yinz options`)
    /// 2. layout options
    ///    (`layout.kdl` / `yinz --layout`)
    /// 3. config options (`config.kdl`)
    pub fn from_cli_args(
        cli_args: &CliArgs,
        paths: &RuntimePaths,
    ) -> Result<ConnectionConfig, ConfigError> {
        // note that this can potentially exit the process
        Setup::handle_setup_commands(cli_args, paths);
        Self::from_cli_args_with(cli_args, false, paths)
    }

    /// Keep the base configuration for the new-tab action even if layout or theme setup fails.
    pub fn for_layout_action(
        cli_args: &CliArgs,
        paths: &RuntimePaths,
    ) -> (Option<Config>, Option<Options>) {
        Self::handle_setup_commands(cli_args, paths);
        let Ok(config) = startup_stage("cli.config", || load_config(cli_args, paths)) else {
            return (None, None);
        };
        let options =
            Self::with_initial_config(cli_args, false, paths, config.clone(), paths.config())
                .ok()
                .map(|(_, _, options, _, _)| options);
        (Some(config), options)
    }

    /// Prepare a native connection with the same checked runtime reads as its window.
    pub fn native_connection_config(
        cli_args: &CliArgs,
        paths: &RuntimePaths,
    ) -> Result<ConnectionConfig, ConfigError> {
        Self::from_cli_args_with(cli_args, true, paths)
    }

    fn from_cli_args_with(
        cli_args: &CliArgs,
        checked: bool,
        paths: &RuntimePaths,
    ) -> Result<ConnectionConfig, ConfigError> {
        let search = paths.config();
        let load = if checked {
            Config::load_checked
        } else {
            Config::load
        };
        let config = startup_stage("cli.config", || load_config_with(cli_args, load, search))?;
        Self::with_initial_config(cli_args, checked, paths, config, search)
    }

    pub fn named_connection_config(
        cli_args: &CliArgs,
        paths: &RuntimePaths,
    ) -> Result<
        (
            ConnectionConfig,
            yinz_runtime::session_checkpoint::NamedConfig,
        ),
        ConfigError,
    > {
        let (config, choice) = Config::select_named_config(
            cli_args.config.as_deref(),
            cli_args.config_dir.as_deref(),
            paths.config(),
        )?;
        let mut selected = cli_args.clone();
        selected.config_dir = choice.layers.clone();
        selected.config = choice.main.clone();
        Ok((
            Self::with_initial_config(&selected, true, paths, config, &ConfigSearch::empty())?,
            choice,
        ))
    }

    fn with_initial_config(
        cli_args: &CliArgs,
        checked: bool,
        paths: &RuntimePaths,
        config: Config,
        search: &ConfigSearch,
    ) -> Result<ConnectionConfig, ConfigError> {
        let load_layout_and_config = if checked {
            yinz_config::config::load_checked_layout_and_config
        } else {
            yinz_config::config::load_layout_and_config
        };
        let apply_themes = theme_loader(checked);
        let cli_config_options = cli_args.options();

        let mut config_without_layout = config.clone();
        let (layout_info, mut config) = startup_stage("cli.layout", || {
            load_layout_and_config(
                cli_config_options.as_ref(),
                config,
                cli_args.config_dir.clone(),
                cli_args.config.as_deref(),
                cli_args.layout_string.as_deref(),
                cli_args.layout.as_deref(),
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                search,
            )
        })?;

        let config_options = startup_stage("cli.themes", || {
            apply_themes(
                &mut config,
                cli_config_options.clone(),
                cli_args.config_dir.clone(),
                search,
            )
        })?;
        let config_options_without_layout = startup_stage("cli.themes_without_layout", || {
            yinz_config::config::apply_themes_unlogged(
                &mut config_without_layout,
                cli_config_options,
                cli_args.config_dir.clone(),
                checked,
                search,
            )
        })?;

        if let Some(Command::Setup(setup)) = &cli_args.command {
            setup
                .from_cli_with_options(cli_args, &config_options, &config, paths)
                .map_or_else(
                    |e| {
                        eprintln!("{:?}", e);
                        process::exit(1);
                    },
                    |_| {},
                );
        };
        Ok((
            config,
            layout_info,
            config_options,
            config_without_layout,
            config_options_without_layout,
        ))
    }

    /// General setup helpers
    pub fn from_cli(&self, search: &ConfigSearch) -> Result<()> {
        if self.clean {
            return Ok(());
        }

        if self.dump_config {
            dump_default_config()?;
            std::process::exit(0);
        }

        if let Some(shell) = self.generate_completion {
            Self::generate_completion(shell).context("generate shell completions")?;
            std::process::exit(0);
        }

        if let Some(shell) = &self.generate_auto_start {
            Self::generate_auto_start(shell);
            std::process::exit(0);
        }

        if let Some(layout) = &self.dump_layout {
            dump_specified_layout(layout, search)?;
            std::process::exit(0);
        }

        if let Some(swap_layout) = &self.dump_swap_layout {
            dump_specified_swap_layout(swap_layout)?;
            std::process::exit(0);
        }

        Ok(())
    }

    /// Checks the merged configuration
    pub fn from_cli_with_options(
        &self,
        opts: &CliArgs,
        config_options: &Options,
        config: &Config,
        paths: &RuntimePaths,
    ) -> Result<()> {
        if self.check {
            Setup::check_defaults_config(opts, config_options, config, paths)?;
            std::process::exit(0);
        }

        Ok(())
    }

    pub fn check_defaults_config(
        opts: &CliArgs,
        config_options: &Options,
        config: &Config,
        paths: &RuntimePaths,
    ) -> std::io::Result<()> {
        let search = paths.config();
        let data_dir = opts
            .data_dir
            .clone()
            .unwrap_or_else(|| paths.data_dir().to_path_buf());
        let config_dir = opts
            .config_dir
            .clone()
            .or_else(|| search.find_default_config_dir());
        let layout_dir = config_options
            .layout_dir
            .clone()
            .or_else(|| get_layout_dir(config_dir.clone()));
        // The same helper the session uses, so this reports the folder plugins are actually
        // loaded from - absolutized included.
        let user_plugin_dir =
            user_plugin_dir_for(config_options.user_plugin_dir.clone(), config_dir.clone());
        let system_data_dir =
            std::path::Path::new(yinz_runtime::consts::SYSTEM_DEFAULT_DATA_DIR_PREFIX)
                .join("share/yinz");
        let config_file =
            Config::config_file_path(opts.config.as_deref(), opts.config_dir.as_deref(), search);

        let mut message = Vec::new();

        writeln!(message, "[Version]: {:?}", VERSION)?;
        if let Some(config_dir) = config_dir {
            writeln!(message, "[CONFIG DIR]: \"{}\"", config_dir.display())?;
        } else {
            writeln!(message, "[CONFIG DIR]: Not Found")?;
            let mut default_config_dirs = search
                .default_config_dirs()
                .iter()
                .filter_map(|p| p.clone())
                .collect::<Vec<PathBuf>>();
            default_config_dirs.dedup();
            writeln!(
                message,
                " On your system yinz looks in the following config directories by default:"
            )?;
            for dir in default_config_dirs {
                writeln!(message, " \"{}\"", dir.display())?;
            }
        }
        if let Some(config_file) = config_file {
            writeln!(
                message,
                "[LOOKING FOR CONFIG FILE FROM]: \"{}\"",
                config_file.display()
            )?;
            // Check the file as the session loads it: layouts its actions name resolve
            // against the session's layout dir.
            let session_layout_dir =
                yinz_config::config::session_layout_dir(opts.config_dir.as_deref(), search);
            match Config::check_file(&config_file, session_layout_dir.as_deref()) {
                Ok(unknown) if unknown.is_empty() => {
                    writeln!(message, "[CONFIG FILE]: Well defined.")?
                },
                Ok(unknown) => {
                    for setting in unknown {
                        writeln!(
                            message,
                            "[CONFIG FILE]: Unknown top-level setting {setting}"
                        )?;
                    }
                },
                Err(e) => writeln!(
                    message,
                    "[CONFIG ERROR]: {}. \n By default, yinz loads default configuration",
                    e
                )?,
            }
            // Earlier versions created the home directory by themselves, which hid this one.
            if opts.config.is_none()
                && opts.config_dir.is_none()
                && let Some(ignored) = search
                    .xdg_config_dir()
                    .map(|dir| dir.join(CONFIG_NAME))
                    .filter(|ignored| ignored.exists() && !same_file(ignored, &config_file))
            {
                writeln!(
                    message,
                    "[IGNORED CONFIG FILE]: \"{}\"\n The directory of the file above comes first. Keep your configuration in one of the two, or pass --config-dir.",
                    ignored.display()
                )?;
            }
        } else {
            writeln!(message, "[CONFIG FILE]: Not Found")?;
            writeln!(
                message,
                " By default yinz looks for [{}], in the configuration directory",
                CONFIG_NAME,
            )?;
        }
        for file in &config.skipped_themes {
            writeln!(message, "[THEME ERROR]: {}", file.message)?;
        }
        let session_layout_dir =
            yinz_config::config::session_layout_dir(opts.config_dir.as_deref(), search);
        for problem in config.layout_problems(session_layout_dir.as_deref()) {
            writeln!(message, "[LAYOUT ERROR]: {problem}")?;
        }
        writeln!(message, "[CACHE DIR]: {}", paths.cache_dir().display())?;
        writeln!(message, "[DATA DIR]: \"{}\"", data_dir.display())?;
        writeln!(message, "[BUILTIN PLUGINS]: Rust SDK builtins")?;
        if let Some(layout_dir) = layout_dir {
            writeln!(message, "[LAYOUT DIR]: \"{}\"", layout_dir.display())?;
        } else {
            writeln!(message, "[LAYOUT DIR]: Not Found")?;
        }
        // Reported whether or not it exists, as the layout dir is: the path is the useful
        // answer, and nothing creates this folder until something writes a plugin into it.
        if let Some(user_plugin_dir) = user_plugin_dir {
            writeln!(
                message,
                "[USER PLUGIN DIR]: \"{}\"",
                user_plugin_dir.display()
            )?;
        } else {
            writeln!(message, "[USER PLUGIN DIR]: Not Found")?;
        }
        writeln!(
            message,
            "[SYSTEM DATA DIR]: \"{}\"",
            system_data_dir.display()
        )?;

        writeln!(message, "[ARROW SEPARATOR]: {}", ARROW_SEPARATOR)?;
        writeln!(message, " Is the [ARROW_SEPARATOR] displayed correctly?")?;
        writeln!(message, " If not you may want to either start yinz with a compatible mode: 'yinz options --simplified-ui true'")?;
        writeln!(
            message,
            " Or use a font that includes this glyph, such as a Nerd Font."
        )?;
        writeln!(message, "[MOUSE INTERACTION]: ")?;
        writeln!(
            message,
            " Can be temporarily disabled through pressing the [SHIFT] key."
        )?;
        writeln!(message, " If that doesn't fix any issues consider to disable the mouse handling of yinz: 'yinz options --disable-mouse-mode'")?;

        let default_editor = std::env::var("EDITOR")
            .or_else(|_| std::env::var("VISUAL"))
            .unwrap_or_else(|_| String::from("Not set, checked $EDITOR and $VISUAL"));
        writeln!(message, "[DEFAULT EDITOR]: {}", default_editor)?;
        writeln!(message, "[FEATURES]: {:?}", FEATURES)?;

        std::io::stdout().write_all(&message)?;

        Ok(())
    }
    fn generate_completion(shell: CompletionShell) -> std::io::Result<()> {
        let (generator, extra) = match shell {
            CompletionShell::Bash => (Shell::Bash, BASH_EXTRA_COMPLETION),
            CompletionShell::Elvish => (Shell::Elvish, &[][..]),
            CompletionShell::Fish => (Shell::Fish, FISH_EXTRA_COMPLETION),
            CompletionShell::Zsh => (Shell::Zsh, ZSH_EXTRA_COMPLETION),
        };
        let mut out = std::io::stdout();
        let mut command = CliArgs::command();
        clap_complete::generate(generator, &mut command, "yinz", &mut out);
        out.write_all(extra)?;
        if matches!(shell, CompletionShell::Fish) {
            let commands = Self::session_commands(&command).join(" ");
            writeln!(
                out,
                r#"complete -c yinz -n "__fish_seen_subcommand_from {commands}" -f -a "(__yinz_complete_sessions)" -d Session"#
            )?;
        }
        Ok(())
    }

    fn session_commands(command: &clap::Command) -> Vec<&str> {
        command
            .get_subcommands()
            .filter(|cmd| !cmd.is_hide_set())
            .filter(|cmd| {
                cmd.get_positionals().next().is_some_and(|arg| {
                    matches!(arg.get_id().as_str(), "session_name" | "target_session")
                })
            })
            .flat_map(clap::Command::get_name_and_visible_aliases)
            .collect()
    }

    fn generate_auto_start(shell: &str) {
        let shell: Shell = match shell.to_lowercase().parse() {
            Ok(shell) => shell,
            _ => {
                eprintln!("Unsupported shell: {}", shell);
                std::process::exit(1);
            },
        };

        let mut out = std::io::stdout();
        match shell {
            Shell::Bash => {
                let _ = out.write_all(BASH_AUTO_START_SCRIPT);
            },
            Shell::Fish => {
                let _ = out.write_all(FISH_AUTO_START_SCRIPT);
            },
            Shell::Zsh => {
                let _ = out.write_all(ZSH_AUTO_START_SCRIPT);
            },
            _ => {},
        }
    }
    fn handle_setup_commands(cli_args: &CliArgs, paths: &RuntimePaths) {
        if let Some(Command::Setup(setup)) = &cli_args.command {
            setup.from_cli(paths.config()).map_or_else(
                |e| {
                    eprintln!("{:?}", e);
                    process::exit(1);
                },
                |_| {},
            );
        };
    }
}

/// Whether two paths lead to one file, for instance through a linked directory.
fn same_file(one: &Path, other: &Path) -> bool {
    one == other
        || matches!((one.canonicalize(), other.canonicalize()), (Ok(one), Ok(other)) if one == other)
}

#[cfg(test)]
#[path = "unit/setup_setup_test.rs"]
mod setup_test;
