use crate::{
    args::{tests::try_parse_cli, CliArgs, Command, SessionCommand, Sessions},
    options::merge_from_cli,
    setup::Setup,
};
use clap::Parser;
use yinz_runtime::errors::prelude::*;
use yinz_types::input::options::Options;

fn boolean_options(value: Option<bool>) -> Options {
    Options {
        simplified_ui: value,
        disable_splash_screen: value,
        screensaver: value,
        agent_double_escape: value,
        mouse_mode: value,
        mouse_hover_effects: value,
        mouse_hover_pane_highlight: value,
        mouse_hover_tips: value,
        mouse_hover_bars: value,
        mouse_hover_plugins: value,
        detachable_panes: value,
        pane_frames: value,
        auto_layout: value,
        mirror_session: value,
        session_serialization: value,
        serialize_pane_viewport: value,
        focus_follows_mouse: value,
        mouse_click_through: value,
        context_menu_on_right_click: value,
        ..Default::default()
    }
}

#[test]
fn explicit_cli_booleans_override_config_and_can_be_applied_twice() {
    for configured in [None, Some(false), Some(true)] {
        for supplied in [None, Some(false), Some(true)] {
            let base = boolean_options(configured);
            let cli = boolean_options(supplied);
            assert_eq!(
                Options::from(crate::options::CliOptions::from(cli.clone())),
                cli
            );
            let expected = boolean_options(supplied.or(configured));
            let merged = merge_from_cli(&base, cli.clone());
            assert_eq!(merged, expected, "config={configured:?}, cli={supplied:?}");
            assert_eq!(merge_from_cli(&merged, cli), expected);
        }
    }
}

#[test]
fn attach_boolean_options_survive_setup_and_the_final_command_merge() -> Result<()> {
    crate::with_cli_stack(|| -> Result<()> {
        let config_dir = tempfile::tempdir().context("create isolated config directory")?;
        let config_path = config_dir.path().join("config.kdl");
        for configured in [false, true] {
            std::fs::write(
                &config_path,
                format!("pane_frames {configured}\ndisable_splash_screen {configured}\n"),
            )
            .context("write test configuration")?;
            for supplied in [None, Some(false), Some(true)] {
                let mut argv = vec![
                    "yinz".to_owned(),
                    "--config-dir".to_owned(),
                    config_dir.path().display().to_string(),
                    "attach".to_owned(),
                    "example".to_owned(),
                    "options".to_owned(),
                ];
                if let Some(value) = supplied {
                    argv.extend(["--pane-frames".to_owned(), value.to_string()]);
                    argv.extend(["--disable-splash-screen".to_owned(), value.to_string()]);
                }
                let args = CliArgs::try_parse_from(argv).context("parse attach options")?;
                let (_, _, options, _, options_without_layout) = Setup::from_cli_args(
                    &args,
                    &yinz_runtime::RuntimePaths::from_process().unwrap(),
                )
                .map_err(|error| anyhow!("load attach configuration: {error}"))?;
                let Some(Command::Sessions(Sessions::Attach {
                    options: Some(cli), ..
                })) = args.command
                else {
                    return Err(anyhow!("expected attach options"));
                };
                let SessionCommand::Options(cli) = *cli;
                assert_eq!(cli.pane_frames, supplied);
                assert_eq!(cli.disable_splash_screen, supplied);
                let expected = Some(supplied.unwrap_or(configured));
                for base in [options, options_without_layout] {
                    assert_eq!(base.pane_frames, expected);
                    assert_eq!(base.disable_splash_screen, expected);
                    // The attach command reapplies its options after Setup::from_cli_args.
                    assert_eq!(
                        merge_from_cli(&base, cli.clone().into()).pane_frames,
                        expected,
                        "config={configured}, cli={supplied:?}"
                    );
                    assert_eq!(
                        merge_from_cli(&base, cli.clone().into()).disable_splash_screen,
                        expected
                    );
                }
            }
        }
        Ok(())
    })
}

#[test]
fn save_intervals_from_the_cli_must_fit_the_kdl_and_timer_range() {
    let parse = |value: &str| {
        try_parse_cli([
            "yinz",
            "terminal",
            "demo",
            "options",
            "--serialization-interval",
            value,
        ])
    };
    for invalid in ["0", "-1", "9223372036854775808"] {
        assert!(parse(invalid).is_err(), "accepted {invalid} seconds");
    }
    for seconds in [1, 60, i64::MAX] {
        let value = seconds.to_string();
        let Some(Command::Terminal(args)) = parse(&value).unwrap().command else {
            panic!("expected terminal")
        };
        let options = Options::from(args.session_options().unwrap().clone());
        assert_eq!(
            options.serialization_interval.unwrap().get(),
            seconds.unsigned_abs()
        );
    }
}

#[test]
fn native_cli_sizes_fit_the_opening_message() {
    for flag in [
        "--scroll-buffer-size",
        "--scrollback-lines-to-serialize",
        "--agent-pane-min-columns",
        "--agent-pane-min-rows",
    ] {
        let parse = |value| try_parse_cli(["yinz", "terminal", "demo", "options", flag, value]);
        let Some(Command::Terminal(args)) = parse("4294967295").unwrap().command else {
            panic!("expected terminal")
        };
        let raw = args.session_options().unwrap();
        raw.validate_native_overrides().unwrap();
        let value = match flag {
            "--scroll-buffer-size" => raw.scroll_buffer_size,
            "--scrollback-lines-to-serialize" => raw.scrollback_lines_to_serialize,
            "--agent-pane-min-columns" => raw.agent_pane_min_columns,
            "--agent-pane-min-rows" => raw.agent_pane_min_rows,
            _ => unreachable!(),
        };
        assert_eq!(value, Some(u32::MAX as usize));
        let error = match parse("4294967296") {
            Ok(CliArgs {
                command: Some(Command::Terminal(args)),
                ..
            }) => args
                .session_options()
                .unwrap()
                .validate_native_overrides()
                .unwrap_err()
                .to_string(),
            Err(error) if usize::BITS < 64 => error.to_string(),
            other => panic!("unexpected parse result: {other:?}"),
        };
        assert!(error.contains(flag), "{error}");
        if usize::BITS >= 64 {
            assert!(error.contains("4294967295"), "{error}");
        }
    }
    #[cfg(target_pointer_width = "64")]
    {
        let cli = try_parse_cli([
            "yinz",
            "terminal",
            "demo",
            "options",
            "--max-agent-width",
            "4294967296",
        ])
        .unwrap();
        let Some(Command::Terminal(args)) = cli.command else {
            panic!("expected terminal")
        };
        let raw = args.session_options().unwrap();
        raw.validate_native_overrides().unwrap();
        assert_eq!(raw.max_agent_width, Some(4294967296));
    }
}

#[cfg(unix)]
#[test]
fn native_cli_paths_fit_the_opening_message() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let parse = |tail: &[&OsStr]| {
        let cli = try_parse_cli(
            ["yinz", "terminal", "demo", "options"]
                .map(OsStr::new)
                .into_iter()
                .chain(tail.iter().copied()),
        )
        .unwrap();
        let Some(Command::Terminal(args)) = cli.command else {
            panic!("expected terminal")
        };
        args
    };
    let omitted = parse(&[]);
    let raw = omitted.session_options().unwrap();
    raw.validate_native_overrides().unwrap();
    assert!(raw.default_shell.is_none());
    let shell = OsStr::new("/bin/雪�");
    let valid = parse(&[OsStr::new("--default-shell"), shell]);
    let raw = valid.session_options().unwrap();
    raw.validate_native_overrides().unwrap();
    assert_eq!(
        raw.default_shell.as_deref(),
        Some(std::path::Path::new(shell))
    );
    for flag in [
        "--default-shell",
        "--default-cwd",
        "--default-layout",
        "--layout-dir",
        "--theme-dir",
        "--user-plugin-dir",
        "--scrollback-editor",
    ] {
        let invalid = parse(&[OsStr::new(flag), OsStr::from_bytes(b"/bad/\xff")]);
        let error = invalid
            .session_options()
            .unwrap()
            .validate_native_overrides()
            .unwrap_err()
            .to_string();
        assert!(error.contains(flag) && error.contains("UTF-8"), "{error}");
    }
}
