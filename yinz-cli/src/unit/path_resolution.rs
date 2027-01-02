use super::*;
use clap::Parser;
use yinz_types::input::layout::{RunPluginLocation, RunPluginOrAlias};

fn translate(args: &[&str], paths: PathResolution) -> Vec<Action> {
    let args: Vec<String> = ["yinz", "action"]
        .into_iter()
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect();
    let parsed = crate::with_cli_stack(move || crate::args::CliArgs::try_parse_from(args)).unwrap();
    let Some(crate::args::Command::Action(action)) = parsed.command else {
        panic!("expected action")
    };
    actions_from_cli(*action, paths, None).unwrap()
}

fn local(base: &str) -> PathResolution {
    let base = PathBuf::from(base);
    PathResolution::Local(Box::new(move || base.clone()))
}

#[test]
fn cwd_defaults_and_explicit_paths_follow_the_selected_mode() {
    for base in [Some("/caller"), Some(""), None] {
        for cwd in [None, Some("relative/work"), Some("/absolute/work")] {
            let expected = match base {
                Some(base) => Some(match cwd {
                    Some(cwd) => PathBuf::from(base).join(cwd),
                    None => PathBuf::from(base),
                }),
                None => cwd.map(PathBuf::from),
            };
            for command in ["new-pane", "new-tab", "pipe"] {
                let mut args = vec![command];
                if let Some(cwd) = cwd {
                    args.extend([
                        if command == "pipe" {
                            "--plugin-cwd"
                        } else {
                            "--cwd"
                        },
                        cwd,
                    ]);
                }
                if command == "new-pane" {
                    args.extend(["--", "/usr/bin/true"]);
                }
                let actions = translate(&args, base.map_or(PathResolution::Session, local));
                let actual = match &actions[0] {
                    Action::NewTiledPane {
                        command: Some(command),
                        ..
                    } => &command.cwd,
                    Action::NewTab { cwd, .. } | Action::CliPipe { cwd, .. } => cwd,
                    other => panic!("unexpected action: {other:?}"),
                };
                assert_eq!(actual, &expected, "{args:?}, base {base:?}");
            }
        }
    }
}

#[test]
fn edit_paths_follow_the_selected_cwd() {
    for base in [Some("/caller"), None] {
        for cwd in [None, Some("relative/work"), Some("/absolute/work")] {
            for file in ["relative/file.rs", "/absolute/file.rs"] {
                let mut args = vec!["edit", file];
                if let Some(cwd) = cwd {
                    args.extend(["--cwd", cwd]);
                }
                let actions = translate(&args, base.map_or(PathResolution::Session, local));
                let expected_cwd = match base {
                    Some(base) => Some(PathBuf::from(base).join(cwd.unwrap_or(""))),
                    None => cwd.map(PathBuf::from),
                };
                let expected_file = match base {
                    Some(_) => expected_cwd.as_ref().unwrap().join(file),
                    None => PathBuf::from(file),
                };
                let Action::EditFile { payload, .. } = &actions[0] else {
                    panic!("expected edit action")
                };
                assert_eq!(payload.cwd, expected_cwd);
                assert_eq!(payload.path, expected_file);
            }
        }
    }
}

#[test]
fn dump_screen_writes_relative_paths_in_the_callers_directory() {
    for (base, path, expected) in [
        (Some("/caller"), Some("out.txt"), Some("/caller/out.txt")),
        (Some("/caller"), Some("/abs/out.txt"), Some("/abs/out.txt")),
        (None, Some("out.txt"), Some("out.txt")),
        (None, Some("/abs/out.txt"), Some("/abs/out.txt")),
        (Some("/caller"), None, None),
        (None, None, None),
    ] {
        let mut args = vec!["dump-screen"];
        args.extend(path.into_iter().flat_map(|path| ["--path", path]));
        let actions = translate(&args, base.map_or(PathResolution::Session, local));
        let Action::DumpScreen { file_path, .. } = &actions[0] else {
            panic!("expected dump action")
        };
        assert_eq!(file_path.as_deref(), expected, "{args:?}, base {base:?}");
    }
}

#[test]
fn dump_screen_rejects_paths_it_cannot_send_exactly() {
    use std::os::unix::ffi::OsStringExt;

    let invalid = || PathBuf::from(std::ffi::OsString::from_vec(b"out-\xff.txt".to_vec()));
    let dump = |path, paths| {
        let action = CliAction::DumpScreen {
            path: Some(path),
            full: false,
            pane_id: None,
            ansi: false,
        };
        actions_from_cli(action, paths, None)
    };
    for (path, paths) in [
        (invalid(), local("/caller")),
        (invalid(), PathResolution::Session),
        ("out.txt".into(), PathResolution::Local(Box::new(invalid))),
    ] {
        let error = dump(path, paths).unwrap_err();
        assert!(error.contains("UTF-8"), "{error}");
    }
}

#[test]
fn session_edit_keeps_filename_and_relative_cwd_separate() {
    let actions = translate(
        &["edit", "note.md", "--cwd", "work"],
        PathResolution::Session,
    );
    let Action::EditFile { payload, .. } = &actions[0] else {
        panic!("expected edit action")
    };
    assert_eq!(payload.path, PathBuf::from("note.md"));
    assert_eq!(payload.cwd, Some(PathBuf::from("work")));
}

#[test]
fn plugin_files_and_aliases_use_explicit_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let relative = "relative/plugin.kdl";
    let absolute = base.join("absolute/plugin.kdl");
    for session in [false, true] {
        for url in [
            format!("file:{relative}"),
            format!("file:{}", absolute.display()),
            "my-plugin".into(),
        ] {
            for command in [
                "launch-plugin",
                "launch-or-focus-plugin",
                "start-or-reload-plugin",
                "new-pane",
                "new-tab",
            ] {
                let args = if command == "new-pane" {
                    vec![command, "--plugin", &url]
                } else if command == "new-tab" {
                    vec![command, "--initial-plugin", &url]
                } else {
                    vec![command, "--", &url]
                };
                let paths = if session {
                    PathResolution::Session
                } else {
                    local(base.to_str().unwrap())
                };
                let actions = translate(&args, paths);
                let plugin = match &actions[0] {
                    Action::LaunchPlugin { plugin, .. }
                    | Action::LaunchOrFocusPlugin { plugin, .. }
                    | Action::StartOrReloadPlugin { plugin }
                    | Action::NewTiledPluginPane { plugin, .. } => plugin,
                    Action::NewTab {
                        initial_panes: Some(panes),
                        ..
                    } => {
                        let yinz_types::data::CommandOrPlugin::Plugin(plugin) = &panes[0] else {
                            panic!("expected initial plugin")
                        };
                        plugin
                    },
                    other => panic!("unexpected action: {other:?}"),
                };
                if url == "my-plugin" {
                    assert!(matches!(plugin, RunPluginOrAlias::Alias(alias) if alias.name == url));
                } else {
                    let expected = if url == format!("file:{relative}") {
                        if session {
                            PathBuf::from(relative)
                        } else {
                            base.join(relative)
                        }
                    } else {
                        absolute.clone()
                    };
                    assert_eq!(
                        plugin.get_run_plugin().unwrap().location,
                        RunPluginLocation::File(expected),
                        "{args:?}, session {session}"
                    );
                }
            }
        }
    }
}

#[test]
fn empty_local_cwd_still_resolves_plugin_files_locally() {
    let actions = translate(
        &["launch-plugin", "--", "file:relative/plugin.kdl"],
        local(""),
    );
    let Action::LaunchPlugin { plugin, cwd, .. } = &actions[0] else {
        panic!("expected plugin")
    };
    assert_eq!(*cwd, Some(PathBuf::new()));
    assert_eq!(
        plugin.get_run_plugin().unwrap().location,
        RunPluginLocation::File(std::env::current_dir().unwrap().join("relative/plugin.kdl"))
    );
}

#[test]
fn empty_local_cwd_keeps_layout_references_local() {
    let dir = tempfile::tempdir().unwrap();
    let layout = dir.path().join("local.kdl");
    let source = "layout { pane; }\n";
    std::fs::write(&layout, source).unwrap();
    let args = [
        "switch-session",
        "other",
        "--layout",
        layout.to_str().unwrap(),
    ];
    let actions = translate(&args, local(""));
    assert!(
        matches!(&actions[0], Action::SwitchSession { layout: Some(yinz_types::data::LayoutInfo::File(path, _)), .. } if path == layout.to_str().unwrap())
    );
    let actions = translate(&args, PathResolution::Session);
    assert!(
        matches!(&actions[0], Action::SwitchSession { layout: Some(yinz_types::data::LayoutInfo::Stringified(text)), .. } if text == source)
    );
}

#[test]
fn explicit_default_shell_directory_survives_each_pane_placement_and_ipc() {
    use yinz_ipc::client_server_contract::client_server_contract::Action as IpcAction;

    for placement in ["", "--in-place", "--stacked", "--floating", "--blocking"] {
        let mut args = vec!["new-pane", "--cwd", "sub"];
        if !placement.is_empty() {
            args.push(placement);
        }
        for (paths, expected) in [
            (local("/caller"), "/caller/sub"),
            (PathResolution::Session, "sub"),
        ] {
            let mut actions = translate(&args, paths);
            let wire = IpcAction::try_from(actions.remove(0)).unwrap();
            let action = Action::try_from(wire).unwrap();
            let command = match &action {
                Action::NewTiledPane { command, .. }
                | Action::NewInPlacePane { command, .. }
                | Action::NewStackedPane { command, .. }
                | Action::NewFloatingPane { command, .. }
                | Action::NewBlockingPane { command, .. } => command.as_ref().unwrap(),
                other => panic!("wrong action {other:?}"),
            };
            assert!(command.use_default_shell);
            assert_eq!(command.cwd, Some(expected.into()));
        }
    }
    assert!(matches!(
        translate(&["new-pane"], local("/caller"))[0],
        Action::NewTiledPane { command: None, .. }
    ));
    assert!(
        matches!(&translate(&["new-pane", "--cwd", "/there", "--", ""], local("/caller"))[0],
        Action::NewTiledPane { command: Some(command), .. } if !command.use_default_shell)
    );
}

#[test]
fn new_tab_layout_resolves_local_directories_without_changing_ssh_paths() {
    use yinz_types::input::layout::Run;
    for (base, command, override_dir, expected) in [
        ("", "", None, "/caller"),
        (r#"cwd="/declared""#, "", None, "/declared"),
        (
            r#"cwd="declared""#,
            r#"cwd="src""#,
            None,
            "/caller/declared/src",
        ),
        (
            r#"cwd="/declared""#,
            r#"cwd="src""#,
            Some("explicit"),
            "/caller/explicit/src",
        ),
    ] {
        let source = format!(r#"layout {base} {{ pane command="git" {command}; }}"#);
        let mut args = vec!["new-tab", "--layout-string", &source];
        if let Some(dir) = override_dir {
            args.extend(["--cwd", dir]);
        }
        let actions = translate(&args, local("/caller"));
        let Action::NewTab {
            tiled_layout: Some(tiled),
            ..
        } = &actions[0]
        else {
            panic!("expected a tab")
        };
        assert_eq!(
            tiled.children[0].run.as_ref().unwrap().get_cwd(),
            Some(expected.into()),
            "{source}"
        );
    }
    let source = r#"layout {
        pane command="pwd"
        pane command="pwd" ssh="box"
        floating_panes { pane command="ls" ssh="box" cwd="remote"; }
    }"#;
    let actions = translate(&["new-tab", "--layout-string", source], local("/caller"));
    let Action::NewTab {
        tiled_layout: Some(tiled),
        floating_layouts,
        ..
    } = &actions[0]
    else {
        panic!("expected a tab")
    };
    assert_eq!(
        tiled.children[0].run.as_ref().unwrap().get_cwd(),
        Some("/caller".into())
    );
    assert!(
        matches!(&tiled.children[1].run, Some(Run::Command(cmd)) if cmd.target.is_remote() && cmd.cwd.is_none())
    );
    assert_eq!(
        floating_layouts[0].run.as_ref().unwrap().get_cwd(),
        Some("remote".into())
    );
}

#[test]
fn new_tab_file_and_inline_layouts_respect_tab_focus_and_no_focus() {
    let source = r#"layout { tab name="one"; tab name="two" focus=true; }"#;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("tabs.kdl");
    std::fs::write(&file, source).unwrap();
    for (flag, value) in [
        ("--layout", file.to_str().unwrap()),
        ("--layout-string", source),
    ] {
        for no_focus in [false, true] {
            let mut args = vec!["new-tab", flag, value];
            if no_focus {
                args.push("--no-focus");
            }
            let actions = translate(&args, local("/caller"));
            let focus = actions
                .iter()
                .map(|action| {
                    let Action::NewTab {
                        should_change_focus_to_new_tab,
                        ..
                    } = action
                    else {
                        panic!("expected a tab")
                    };
                    *should_change_focus_to_new_tab
                })
                .collect::<Vec<_>>();
            assert_eq!(focus, [false, !no_focus]);
        }
    }
}

#[test]
fn initial_commands_and_plugins_inherit_the_actual_layout_slot() {
    use yinz_types::data::CommandOrPlugin;
    use yinz_types::input::layout::Run;

    for launch in [["--", "pwd"], ["--initial-plugin", "files"]] {
        let source = r#"layout cwd="/project" { pane { pane cwd="src"; }; }"#;
        let args = ["new-tab", "--layout-string", source, launch[0], launch[1]];
        let mut actions = translate(&args, local("/caller"));
        let Action::NewTab {
            tiled_layout: Some(mut tiled),
            initial_panes: Some(mut panes),
            ..
        } = actions.remove(0)
        else {
            panic!("missing tab");
        };
        let initial = match panes.remove(0) {
            CommandOrPlugin::Plugin(plugin) => Run::Plugin(plugin),
            CommandOrPlugin::Command(command) => Run::Command(command.into()),
            _ => unreachable!(),
        };
        assert!(tiled.replace_next_empty_slot_with_run(initial));
        let cwd = match tiled.children[0].children[0].run.as_ref().unwrap() {
            Run::Plugin(plugin) => plugin.get_initial_cwd(),
            run => run.get_cwd(),
        };
        assert_eq!(cwd, Some("/project/src".into()), "{args:?}");
    }
}
