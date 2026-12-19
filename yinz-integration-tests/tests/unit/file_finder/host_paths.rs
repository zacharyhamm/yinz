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
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("finder.integration.test.scm");
    std::fs::write(&path, r#"
(for-each (lambda (launch)
  (test (string-append "finder host paths through real PTYs: " launch) (hash "grants" '("RunCommands"))
    (lambda ()
      (define home (test-session "fixture" (hash
        "files" (hash "project/sub/book, #?%23%2523.pdf" "finder-host-path-sentinel")
        "commands" (hash
          "fzf" "set -eu
expected=$(cd \"$HOME/project\" && pwd -P)
[ \"$(pwd -P)\" = \"$expected\" ] || exit 1
input=$(cat)
[ \"$input\" = 'sub/book, #?%23%2523.pdf' ] || exit 2
printf '%s\\n' \"$HOME/project/sub/book, #?%23%2523.pdf\"
"
          "vi" "set -eu
[ \"$#\" -eq 1 ] || exit 3
[ \"$1\" = \"$HOME/project/sub/book, #?%23%2523.pdf\" ] || exit 4
[ \"$(pwd -P)\" = \"$(cd \"$HOME/project/sub\" && pwd -P)\" ] || exit 5
printf 'EDITOR_CWD=%s\\nEDITOR_ARG=%s\\n' \"$(pwd -P)\" \"$1\"
cat \"$1\"
printf '\\nEDITOR_READY\\n'
read release
"))))
      (test-session "start" (hash "columns" 240))
      (test-wait-for-text "yinz-test>")
      (test-session "text" "cd \"$HOME/project\" && printf 'PROJECT_%s\\n' READY")
      (test-session "key" "Enter")
      (test-wait-for-text "PROJECT_READY")
      (if (equal? launch "keyboard") (test-session "key" "Alt e")
        (test-session "load" (hash "path" "yinz:file-finder" "configuration"
          (hash "file_command" "printf '%s\\n' 'sub/book, #?%23%2523.pdf'" "open_pdf" "vi {}"))))
      (test-wait-for-text "EDITOR_READY")
      (define screen (test-session "screen"))
      (assert (string-contains? screen (string-append "EDITOR_CWD=" home "/project/sub")))
      ;; The editor fixture checks the literal argument against $HOME; home here is canonical.
      (assert (string-contains? screen "finder-host-path-sentinel"))
      (test-session "key" "Enter")
      (test-wait-for "finder and editor cleaned up" (lambda ()
        (define panes (test-session "panes"))
        (and (= (length (filter (lambda (pane) (not (hash-ref pane "is_plugin"))) panes)) 1)
          (null? (filter (lambda (pane) (equal? (hash-ref pane "plugin_url") "yinz:file-finder")) panes))
          (not (string-contains? (test-session "screen") "EDITOR_READY"))))))))
  '("keyboard" "typed"))
"#).unwrap();
    let report = yinz_server::plugin_testing::run(
        &yinz_integration_tests::test_env::init().join("data"),
        &path,
        &Default::default(),
        None,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    assert!(report.passed(), "{report:#?}");
}
