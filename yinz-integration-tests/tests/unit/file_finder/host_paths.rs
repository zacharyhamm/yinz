use super::*;

fn check_host_paths(custom_opener: bool) {
    let root = tempfile::Builder::new()
        .prefix("finder-")
        .tempdir_in("/tmp")
        .unwrap();
    let cwd = root.path().join("project");
    let chosen = cwd.join("sub/book, one.pdf");
    std::fs::create_dir_all(chosen.parent().unwrap()).unwrap();
    let viewer = Viewer::at(root.path().join("my-viewer"));
    let path = viewer.path.display();
    let (editor, opener) = if custom_opener {
        (String::new(), format!("open_pdf \"{path} --literal {{}}\""))
    } else {
        (format!("scrollback_editor \"{path}\"\n"), String::new())
    };
    let (mut yinz, _shell) = start_with(
        &format!("{NO_BACKGROUND_PLUGINS}{editor}plugins {{\n file-finder location=\"yinz:file-finder\" cwd=\"{}\" {{\n {opener}\n }}\n}}", root.path().display()),
        Some(format!("layout {{ pane cwd=\"{}\"; }}", cwd.display())),
    );
    let finder = open_finder(&yinz);
    // The folder is outside any repository, so the finder stays in the focused pane's directory.
    let expected = cwd.canonicalize().unwrap();
    wait_for("the finder's directory", || {
        let panes = list_panes(&yinz, true);
        let id = PaneId::Terminal(finder.id);
        let pane = panes.iter().find(|pane| pane.pane_info.id == id)?;
        let actual = pane.pane_cwd.as_ref()?;
        (Path::new(actual).canonicalize().ok()? == expected).then_some(())
    });
    let chosen_path = chosen.to_str().unwrap();
    choose(&yinz, &finder, chosen_path);
    let (pane, viewer_cwd, arguments) = viewer.started(&yinz, &finder);
    assert_eq!(viewer_cwd, expected.join("sub"));
    if custom_opener {
        assert_eq!(arguments, ["--literal", chosen_path]);
    } else {
        assert_eq!(arguments, [chosen_path]);
    }
    enter(&yinz, pane, "");
    assert_retired(&yinz, &finder);
    yinz.quit();
}

#[test]
fn finder_and_custom_opener_keep_host_cwds_and_literal_arguments() {
    check_host_paths(true);
}

#[test]
fn finder_and_editor_keep_host_paths() {
    check_host_paths(false);
}

#[test]
fn real_finder_and_editor_use_the_tmp_project() {
    let root = tempfile::Builder::new().tempdir_in("/tmp").unwrap();
    let project = root.path().canonicalize().unwrap().join("project");
    let relative = "sub/book, #?%23%2523.pdf";
    std::fs::create_dir_all(project.join("sub")).unwrap();
    std::fs::write(project.join(relative), "finder-host-path-sentinel").unwrap();
    let cwd = project.display();
    let bin = yinz_integration_tests::test_env::init().join("provider-bin");
    yinz_test_support::write_warm_script(
        &bin.join("fzf"),
        &format!(
            r#"set -eu
[ "$(pwd -P)" = '{cwd}' ]
[ "$(cat)" = '{relative}' ]
printf '%s\n' '{cwd}/{relative}'"#
        ),
    );
    let editor = Viewer::at(bin.join("vi"));
    let command = format!("echo '{relative}'");
    for keyboard in [true, false] {
        let mut yinz = TestRunner::new(TERMINAL_SIZE)
            .with_config(&format!(
                r#"{NO_BACKGROUND_PLUGINS}plugins {{
 file-finder location="yinz:file-finder" {{
 file_command "{command}"
 open_pdf "vi {{}}"
 }}
}}"#
            ))
            .with_layout(LayoutInfo::Stringified(format!(
                r#"layout {{ pane cwd="{cwd}"; }}"#
            )))
            .start_with_plugin_server(SHELL);
        yinz.wait_until("project shell", |g| g.contains("$ "));
        if keyboard {
            yinz.send_stdin(&keys::alt('e'));
        } else {
            let (code, out) = yinz.run_cli_action_reporting(CliAction::StartOrReloadPlugin {
                url: "yinz:file-finder".into(),
                configuration: Some(yinz_types::input::layout::PluginUserConfiguration::new(
                    std::collections::BTreeMap::from([
                        ("file_command".into(), command.clone()),
                        ("open_pdf".into(), "vi {}".into()),
                    ]),
                )),
                configuration_json: None,
            });
            assert_eq!(code, 0, "{out}");
        }
        yinz.wait_until("editor started", |g| g.contains(VIEWER_READY));
        let record = editor.path.with_extension("started");
        let argv = std::fs::read_to_string(&record).unwrap();
        assert_eq!(argv, format!("{cwd}/sub\0{cwd}/{relative}\0"));
        assert_eq!(
            std::fs::read_to_string(argv.split('\0').nth(1).unwrap()).unwrap(),
            "finder-host-path-sentinel"
        );
        std::fs::remove_file(record).unwrap();
        yinz.send_stdin(b"\r");
        wait_for("only the shell remains", || {
            (panes(&yinz).len() == 1 && terminals(&yinz).len() == 1).then_some(())
        });
        yinz.wait_until("editor closed", |g| {
            g.contains("$ ") && !g.contains(VIEWER_READY)
        });
        yinz.quit();
    }
}
