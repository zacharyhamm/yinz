use super::Setup;
use insta::assert_snapshot;
use std::path::PathBuf;
use yinz_types::data::LayoutInfo;
use {crate::args::CliArgs, crate::args::Command};
use {yinz_config::config::Config, yinz_types::input::options::Options};

#[test]
fn session_completions_follow_public_commands_and_their_aliases() {
    use clap::CommandFactory;

    let mut cli = crate::with_cli_stack(CliArgs::command);
    cli.build();
    let names = Setup::session_commands(&cli);
    for name in [
        "attach",
        "a",
        "watch",
        "w",
        "delete-session",
        "d",
        "kill-session",
        "k",
        "terminal",
    ] {
        assert!(names.contains(&name), "{name} missing from {names:?}");
    }
    for name in ["run", "remote-relay", "setup"] {
        assert!(!names.contains(&name), "{name} included in {names:?}");
    }
}

fn from_cli_args(cli_args: &CliArgs) -> (Config, Option<LayoutInfo>, Options, Config, Options) {
    // Path discovery lives in another crate, so its cfg(test) cannot isolate these tests.
    // Supply a real empty directory instead of reading the developer's config and overlays.
    let config_dir = tempfile::tempdir().unwrap();
    let mut cli_args = cli_args.clone();
    cli_args
        .config_dir
        .get_or_insert_with(|| config_dir.path().to_path_buf());
    let mut result = Setup::from_cli_args(
        &cli_args,
        &yinz_runtime::RuntimePaths::from_process().unwrap(),
    )
    .unwrap();
    // Config is now a dependency, so builtin themes are loaded here as in production.
    // Keep these precedence snapshots focused on the config and layout theme declarations.
    for config in [&mut result.0, &mut result.3] {
        assert!(config
            .themes
            .inner()
            .values()
            .any(|theme| theme.sourced_from_external_file));
        config.themes = yinz_config::theme::Themes::from_data(
            config
                .themes
                .inner()
                .iter()
                .filter(|(_, theme)| !theme.sourced_from_external_file)
                .map(|(name, theme)| (name.clone(), theme.clone()))
                .collect(),
        );
    }
    result
}

#[test]
fn native_session_options_override_layout_and_config() {
    use std::fs;
    use yinz_types::data::InputMode;
    let root = tempfile::tempdir().unwrap();
    let paths =
        yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs::for_root(root.path()))
            .unwrap();
    let config = root.path().join("config.kdl");
    let layouts = root.path().join("custom-layouts");
    fs::create_dir(&layouts).unwrap();
    fs::write(
        &config,
        "default_mode \"locked\"\npane_frames true\nmouse_mode false\ndefault_layout \"compact\"\n",
    )
    .unwrap();
    let chosen = layouts.join("chosen.kdl");
    for (layout_mode, cli_mode, expected) in [
        (true, true, InputMode::Tab),
        (true, false, InputMode::Pane),
        (false, false, InputMode::Locked),
    ] {
        let mode = if layout_mode {
            "default_mode \"pane\"\n"
        } else {
            ""
        };
        fs::write(
            &chosen,
            format!("{mode}pane_frames true\nscroll_buffer_size 765\nlayout {{ pane; }}"),
        )
        .unwrap();
        let mut argv = vec![
            "yinz",
            "--config-dir",
            root.path().to_str().unwrap(),
            "--config",
            config.to_str().unwrap(),
            "terminal",
            "--create",
            "demo",
            "options",
            "--default-layout",
            "chosen",
            "--layout-dir",
            layouts.to_str().unwrap(),
        ];
        if cli_mode {
            argv.extend(["--default-mode", "tab", "--pane-frames", "false"]);
        }
        let args = crate::args::tests::try_parse_cli(argv).unwrap();
        let (_, identity, merged, _, without_layout) =
            Setup::native_connection_config(&args, &paths).unwrap();
        let Some(LayoutInfo::File(file, _)) = identity else {
            panic!("expected selected layout file")
        };
        assert_eq!(
            fs::canonicalize(file).unwrap(),
            chosen.canonicalize().unwrap()
        );
        assert_eq!(merged.default_mode, Some(expected));
        assert_eq!(merged.pane_frames, Some(!cli_mode));
        assert_eq!(merged.mouse_mode, Some(false));
        assert_eq!(merged.scroll_buffer_size, Some(765));
        let (_, window) = Setup::native_window_config(&args, &paths).unwrap();
        assert_eq!(window, without_layout);
        assert_eq!(
            window.default_mode,
            Some(if cli_mode {
                InputMode::Tab
            } else {
                InputMode::Locked
            })
        );
        assert_eq!(window.pane_frames, Some(!cli_mode));
        assert_ne!(window.scroll_buffer_size, Some(765));
    }
}

#[test]
fn default_config_with_no_cli_arguments() {
    let cli_args = CliArgs::default();
    let (config, layout_info, options, _, _) = from_cli_args(&cli_args);
    assert_snapshot!(format!("{:#?}", config));
    assert_snapshot!(format!("{:#?}", layout_info));
    assert_snapshot!(format!("{:#?}", options));
}
#[test]
fn cli_arguments_override_config_options() {
    let cli_args = CliArgs {
        command: Some(Command::Options(Box::new(crate::options::CliOptions {
            simplified_ui: Some(true),
            ..Default::default()
        }))),
        ..Default::default()
    };
    let (_config, _layout_info, options, _, _) = from_cli_args(&cli_args);
    assert_snapshot!(format!("{:#?}", options));
}
#[test]
fn layout_options_override_config_options() {
    let cli_args = CliArgs {
        layout: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/layout-with-options.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        ..Default::default()
    };
    let (_config, layout_info, options, _, _) = from_cli_args(&cli_args);
    assert_snapshot!(format!("{:#?}", options));
    let Some(LayoutInfo::File(layout_path, _)) = layout_info else {
        panic!("layout info doesn't have expected format");
    };
    assert_eq!(
        layout_path,
        format!(
            "{}/src/test-fixtures/layout-with-options.kdl",
            env!("CARGO_MANIFEST_DIR")
        )
    );
}
#[test]
fn cli_arguments_override_layout_options() {
    let cli_args = CliArgs {
        layout: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/layout-with-options.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        command: Some(Command::Options(Box::new(crate::options::CliOptions {
            pane_frames: Some(true),
            ..Default::default()
        }))),
        ..Default::default()
    };
    let (_config, layout_info, options, _, _) = from_cli_args(&cli_args);
    assert_snapshot!(format!("{:#?}", options));
    let Some(LayoutInfo::File(layout_path, _)) = layout_info else {
        panic!("layout info doesn't have expected format");
    };
    assert_eq!(
        layout_path,
        format!(
            "{}/src/test-fixtures/layout-with-options.kdl",
            env!("CARGO_MANIFEST_DIR")
        )
    );
}
#[test]
fn layout_env_vars_override_config_env_vars() {
    let cli_args = CliArgs {
        config: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/config-with-env-vars.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        layout: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/layout-with-env-vars.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        ..Default::default()
    };
    let (config, _layout_info, _options, _, _) = from_cli_args(&cli_args);
    assert_snapshot!(format!("{:#?}", config));
}
#[test]
fn layout_ui_config_overrides_config_ui_config() {
    let cli_args = CliArgs {
        config: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/config-with-ui-config.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        layout: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/layout-with-ui-config.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        ..Default::default()
    };
    let (config, _layout_info, _options, _, _) = from_cli_args(&cli_args);
    assert_snapshot!(format!("{:#?}", config));
}
#[test]
fn layout_themes_override_config_themes() {
    let cli_args = CliArgs {
        config: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/config-with-themes-config.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        layout: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/layout-with-themes-config.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        ..Default::default()
    };
    let (config, _layout_info, _options, _, _) = from_cli_args(&cli_args);
    assert_snapshot!(format!("{:#?}", config));
}
#[test]
fn layout_keybinds_override_config_keybinds() {
    let cli_args = CliArgs {
        config: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/config-with-keybindings-config.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        layout: Some(PathBuf::from(format!(
            "{}/src/test-fixtures/layout-with-keybindings-config.kdl",
            env!("CARGO_MANIFEST_DIR")
        ))),
        ..Default::default()
    };
    let (config, _layout_info, _options, _, _) = from_cli_args(&cli_args);
    assert_snapshot!(format!("{:#?}", config));
}
#[test]
fn layout_repository_aliases_resolve_after_cli_merges() {
    use yinz_types::input::layout::RunPluginLocation;
    let directory = tempfile::tempdir().unwrap();
    let layout_directory = tempfile::tempdir().unwrap();
    let layout = layout_directory.path().join("layout.kdl");
    let source = "plugins { panel repo=\"tools\" entrypoint=\"plugin.kdl\"; }\nlayout { pane; }";
    std::fs::write(&layout, source).unwrap();
    for string_layout in [false, true] {
        let args = CliArgs {
            config_dir: Some(directory.path().to_owned()),
            layout: (!string_layout).then_some(layout.clone()),
            layout_string: string_layout.then(|| source.to_owned()),
            ..Default::default()
        };
        let config =
            Setup::from_cli_args(&args, &yinz_runtime::RuntimePaths::from_process().unwrap())
                .unwrap()
                .0;
        let RunPluginLocation::Git(plugin) = &config.plugins.aliases["panel"].location else {
            panic!("Git alias")
        };
        assert_eq!(
            std::path::Path::new(&plugin.repo),
            directory.path().join("tools")
        );
        assert_eq!(
            config
                .clone()
                .resolve_plugin_repositories(
                    args.config.as_deref(),
                    args.config_dir.as_deref(),
                    &yinz_runtime::ConfigSearch::empty()
                )
                .unwrap(),
            config
        );
    }
}

#[test]
fn cli_config_dir_overrides_defaults() {
    let config_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("test-fixtures")
        .join("config-dirs")
        .join("layout-upside-down");
    let cli_args = CliArgs {
        config_dir: Some(config_dir.clone()),
        ..Default::default()
    };
    let (_, layout_info, _, _, _) = from_cli_args(&cli_args);
    let Some(LayoutInfo::File(layout_path, _)) = layout_info else {
        panic!("layout info has unexpected format");
    };
    let expected = config_dir
        .join("layouts")
        .join("upside-down.kdl")
        .canonicalize()
        .unwrap();
    assert_eq!(layout_path, expected.display().to_string());
}
#[test]
fn cli_config_dir_finds_custom_default() {
    let config_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src")
        .join("test-fixtures")
        .join("config-dirs")
        .join("custom-default-layout");
    let cli_args = CliArgs {
        config_dir: Some(config_dir.clone()),
        ..Default::default()
    };
    let (_, layout_info, _, _, _) = from_cli_args(&cli_args);
    let Some(LayoutInfo::File(layout_path, _)) = layout_info else {
        panic!("layout info has unexpected format");
    };
    let expected = config_dir
        .join("layouts")
        .join("default.kdl")
        .canonicalize()
        .unwrap();
    assert_eq!(layout_path, expected.display().to_string());
}

#[test]
fn cli_with_relative_layout_and_extension() {
    // NOTE: We assume to be in `yinz-cli` root directory. If this doesn't hold, path
    // resolution cannot work (as it actually reads path to ensure they exist).
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(cwd, PathBuf::from(env!("CARGO_MANIFEST_DIR")));

    let cli_args = CliArgs {
        layout: Some(PathBuf::from("src/test-fixtures/layout-with-options.kdl")),
        ..Default::default()
    };
    let (_, layout_info, _, _, _) = from_cli_args(&cli_args);
    let Some(LayoutInfo::File(layout_path, _)) = layout_info else {
        panic!("layout info has unexpected format: {:?}", layout_info);
    };
    let expected = cwd.join("src/test-fixtures/layout-with-options.kdl");
    assert_eq!(layout_path, expected.display().to_string());
}

#[test]
fn cli_with_relative_layout_and_separator() {
    // NOTE: We assume to be in `yinz-cli` root directory. If this doesn't hold, path
    // resolution cannot work (as it actually reads path to ensure they exist).
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(cwd, PathBuf::from(env!("CARGO_MANIFEST_DIR")));

    let cli_args = CliArgs {
        layout: Some(PathBuf::from("src/test-fixtures/layout-with-options")),
        ..Default::default()
    };
    let (_, layout_info, _, _, _) = from_cli_args(&cli_args);
    let Some(LayoutInfo::File(layout_path, _)) = layout_info else {
        panic!("layout info has unexpected format");
    };
    let expected = cwd.join("src/test-fixtures/layout-with-options");
    assert_eq!(layout_path, expected.display().to_string());
}

#[test]
fn layout_string_cli_argument() {
    let layout_kdl = "layout {\n    pane\n    pane\n}\n".to_string();
    let cli_args = CliArgs {
        layout_string: Some(layout_kdl.clone()),
        ..Default::default()
    };
    let (_, layout_info, _, _, _) = from_cli_args(&cli_args);
    let Some(LayoutInfo::Stringified(content)) = layout_info else {
        panic!(
            "layout info should be Stringified variant, got: {:#?}",
            layout_info
        );
    };
    assert_eq!(content, layout_kdl);
}

#[test]
fn discovered_theme_files_and_builtins_are_available_before_and_after_loading_the_layout() {
    let dir = tempfile::tempdir().unwrap();
    let themes = dir.path().join("themes");
    std::fs::create_dir(&themes).unwrap();
    std::fs::write(
        themes.join("local.kdl"),
        include_str!("../test-fixtures/config-with-themes-config.kdl"),
    )
    .unwrap();
    let args = CliArgs {
        config_dir: Some(dir.path().to_owned()),
        ..Default::default()
    };
    let (config, _, _, base, _) =
        Setup::from_cli_args(&args, &yinz_runtime::RuntimePaths::from_process().unwrap()).unwrap();
    let builtins = yinz_config::assets::get_default_themes();
    assert!(!builtins.inner().is_empty());
    for loaded in [&base, &config] {
        assert!(loaded.themes.get_theme("theme-from-config").is_some());
        for name in builtins.inner().keys() {
            assert!(loaded.themes.get_theme(name).is_some(), "{name}");
        }
    }
}

#[test]
fn setup_uses_the_last_config_unless_clean_is_set() {
    use clap::Parser;
    use yinz_runtime::{PathInputs, RuntimePaths};

    let dir = tempfile::tempdir().unwrap();
    let paths = RuntimePaths::resolve(&PathInputs::for_root(dir.path())).unwrap();
    let valid = dir.path().join("valid.kdl");
    let missing = dir.path().join("missing.kdl");
    std::fs::write(&valid, "pane_frames false").unwrap();
    for (first, last, clean) in [
        (&missing, &valid, false),
        (&valid, &missing, false),
        (&valid, &missing, true),
    ] {
        let mut argv = vec![
            "yinz".into(),
            "--config-dir".into(),
            dir.path().as_os_str().to_owned(),
            "--config".into(),
            first.as_os_str().to_owned(),
            "--config".into(),
            last.as_os_str().to_owned(),
            "setup".into(),
        ];
        if clean {
            argv.push("--clean".into());
        }
        let args = crate::with_cli_stack(move || CliArgs::try_parse_from(argv)).unwrap();
        let result = super::load_config(&args, &paths);
        if clean {
            assert_eq!(result.unwrap(), Config::from_default_assets().unwrap());
        } else if *last == valid {
            assert_eq!(result.unwrap().options.pane_frames, Some(false));
        } else {
            let error = result.unwrap_err();
            assert!(
                error.to_string().contains(&missing.display().to_string()),
                "{error}"
            );
        }
    }
}
