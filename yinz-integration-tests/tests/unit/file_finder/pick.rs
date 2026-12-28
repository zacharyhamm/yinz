use super::*;

/// The picker is an SDK builtin, so these tests need the real plugin server and its PTYs.
const SHELL: &str = "printf '$ '; exec cat";

fn picker_session(root: &Path, mode: &str, shell: &str, ready: &str) -> TestSession {
    let project = root.join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("book.pdf"), "").unwrap();
    let extra = if mode == "held-picker" {
        r#" "RunCommands""#
    } else {
        ""
    };
    let path = yinz_test_support::stage_sdk_peer(
        root,
        mode,
        &format!(
            r#"permissions "ReadApplicationState" "MessageAndLaunchOtherPlugins" "ChangeApplicationState"{extra}"#
        ),
    );
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(NO_BACKGROUND_PLUGINS)
        .with_layout(LayoutInfo::Stringified(format!(
            r#"layout {{ pane cwd="{}"; }}"#,
            root.display()
        )))
        .start_with_plugin_server(shell);
    yinz.wait_until("shell ready", |grid| grid.contains(ready));
    yinz_client::store_client::plugin_request(
        &yinz.session_target(),
        yinz_types::cli::PluginRequest {
            operation: yinz_types::cli::PluginOperation::Start,
            target: Some(path.display().to_string()),
            configuration: Some(std::collections::BTreeMap::from([(
                "root".into(),
                project.display().to_string(),
            )])),
            fallback: Some(yinz_types::input::layout::RunPlugin {
                location: yinz_types::input::layout::RunPluginLocation::File(path),
                ..Default::default()
            }),
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap();
    yinz
}

#[test]
fn absolute_roots_work_from_an_exited_pane_but_relative_roots_require_a_cwd() {
    let root = tempfile::tempdir().unwrap();
    let mut yinz = picker_session(root.path(), "held-picker", SHELL, "$ ");
    yinz.wait_until("absolute root opens", |grid| grid.contains("book.pdf"));
    yinz.send_stdin(b"b\r");
    wait_for("held pane pick completes", || {
        terminals(&yinz)
            .into_iter()
            .find(|p| p.pane_info.title == "HELD PICK COMPLETE" && p.pane_info.process.is_held)
    });
    assert_no_plugin_panes(&yinz, "after held pick");
    yinz.quit();
}

#[cfg(target_os = "linux")]
#[test]
fn failed_setup_answers_the_caller_and_allows_another_pick() {
    let root = tempfile::tempdir().unwrap();
    let mut yinz = picker_session(
        root.path(),
        "failed-picker",
        r#"bad=$(printf 'bad\377') && mkdir "$bad" && cd "$bad" && echo MOVED_42; exec cat"#,
        "MOVED_42",
    );
    wait_for("two invalid UTF-8 replies", || {
        terminals(&yinz)
            .into_iter()
            .find(|p| p.pane_info.title == "BOTH PICKS REJECTED")
    });
    assert_no_plugin_panes(&yinz, "after failed setup");
    yinz.send_stdin(b"RESUMED_42\r");
    yinz.wait_until("terminal resumed", |g| g.contains("RESUMED_42"));
    yinz.quit();
}

#[test]
fn awaited_folder_then_pdf_restores_focus_before_second_picker() {
    let root = tempfile::tempdir().unwrap();
    let papers = root.path().join("Papers.pdf");
    std::fs::create_dir(&papers).unwrap();
    std::fs::write(papers.join("quote\n雪.PDF"), "").unwrap();
    let source = yinz_test_support::stage_sdk_peer(
        root.path(),
        "picker",
        r#"
permissions "ReadApplicationState" "MessageAndLaunchOtherPlugins" "ChangeApplicationState""#,
    )
    .join("plugin.kdl");
    let url = url::Url::from_file_path(source).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!(
            r##"
pane_frame_style "full"
plugins {{
  picker location="{url}" {{ root "{}"; }}
  file-finder location="yinz:file-finder" {{
    width "60%"
    fzf_args "--border"
    file_command "exit 77"
    openers_json r#"{{"default":{{"argv":["must-not-run"]}}}}"#
  }}
}}
load_plugins clear-defaults=true {{ "picker"; }}
"##,
            root.path().display()
        ))
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            "layout { pane cwd=\"/tmp\"; }".into(),
        ))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("shell ready", |grid| grid.contains("$ "));
    yinz.wait_until("first picker opens", |grid| {
        assert!(!grid.contains("PICK ERROR"), "{grid}");
        grid.contains("Papers.pdf/") && grid.contains("Ctrl+Enter")
    });
    assert_eq!(running_plugin(&yinz, "strider").pane, Some(true));
    assert_eq!(running_plugin(&yinz, "picker/plugin.kdl").pane, Some(false));
    yinz.send_stdin(b"Papers\r");
    yinz.wait_until("folder opens", |grid| {
        grid.contains("Papers.pdf") && !grid.contains("Papers.pdf/") && grid.contains("Ctrl+Enter")
    });
    yinz.send_stdin(b"\x1b[13;5u");
    yinz.wait_until("second picker retains focus", |grid| {
        assert!(!grid.contains("PICK ERROR"), "{grid}");
        grid.contains("quote") && grid.contains("browse/select file")
    });
    yinz.send_stdin(b"quote\r");
    yinz.wait_until("two awaited picks complete", |grid| {
        assert!(!grid.contains("PICK ERROR"), "{grid}");
        grid.contains("PICK COMPLETE")
    });
    assert!(
        !String::from_utf8_lossy(&yinz.raw_bytes()).contains("PICKER BACKGROUND MUST NEVER SHOW")
    );
    // The picks were made by a plugin with no pane at all; it is still running, headless.
    assert_no_plugin_panes(&yinz, "after the picks");
    let picker = running_plugin(&yinz, "picker/plugin.kdl");
    assert_eq!(picker.pane, Some(false), "{picker:#?}");
    yinz.quit();
}

#[test]
fn focused_plugin_can_pick_then_query_plugin_ids_in_the_same_callback() {
    let root = tempfile::tempdir().unwrap();
    let source = yinz_test_support::stage_sdk_peer(
        root.path(),
        "focused",
        r#"pane
permissions "ReadApplicationState" "MessageAndLaunchOtherPlugins" "ChangeApplicationState""#,
    )
    .join("plugin.kdl");
    let url = url::Url::from_file_path(source).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(NO_BACKGROUND_PLUGINS)
        .with_layout(yinz_types::data::LayoutInfo::Stringified(format!(
            "layout {{ pane cwd=\"{}\" {{ plugin location=\"{url}\"; }}; }}",
            root.path().display()
        )))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("focused plugin ready", |grid| {
        grid.contains("READY TO PICK")
    });
    yinz.send_stdin(b"p");
    yinz.wait_until("Strider opens", |grid| grid.contains("browse/select file"));
    yinz.send_stdin(b"\x1b");
    yinz.wait_until("pick and synchronous query finish", |grid| {
        assert!(!grid.contains("PICK ERROR"), "{grid}");
        grid.contains("PICK AND QUERY COMPLETE")
    });
    yinz.quit();
}

/// Every pane in the session, parked ones included, has to be a terminal.
fn assert_no_plugin_panes(yinz: &TestSession, when: &str) {
    let (code, json) = yinz.run_cli_action_reporting(yinz_cli::args::CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: false,
        all: true,
        json: true,
    });
    assert_eq!(code, 0, "{json}");
    let panes: Vec<yinz_types::data::PaneListEntry> = serde_json::from_str(&json).unwrap();
    assert!(
        panes.iter().all(|pane| !pane.pane_info.is_plugin()),
        "{when}: a picking plugin or its driver has a pane: {panes:#?}"
    );
}

/// The running instance whose location ends with `location`.
fn running_plugin(yinz: &TestSession, location: &str) -> yinz_types::cli::PluginStatus {
    let plugins = yinz_client::store_client::plugin_request(
        &yinz.session_target(),
        yinz_types::cli::PluginRequest {
            operation: yinz_types::cli::PluginOperation::List,
            target: None,
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap()
    .plugins;
    let status = plugins
        .iter()
        .find(|status| status.location.ends_with(location))
        .unwrap_or_else(|| panic!("{location} is not running: {plugins:#?}"))
        .clone();
    assert_eq!(
        status.state,
        yinz_types::cli::PluginState::Running,
        "{status:#?}"
    );
    status
}

/// Wait for the server to lay the wizard out for `size`. The client can replay the previous frame
/// at the new grid size, so its grid does not show that the server has resized the pane.
fn assert_centered_wizard(yinz: &TestSession, size: yinz_types::pane_size::Size) {
    wait_for_centered_wizard(size, || wizard_pane(yinz).geometry.outer);
}

fn wait_for_centered_wizard(
    size: yinz_types::pane_size::Size,
    mut geometry: impl FnMut() -> yinz_types::data::PaneInfoRect,
) {
    let deadline = std::time::Instant::now() + yinz_integration_tests::default_timeout();
    loop {
        let outer = geometry();
        let (x, y) = (outer.x.get(), outer.y.get());
        let (cols, rows) = (outer.columns.get(), outer.rows.get());
        if cols == 96.min(size.cols - 2)
            && rows == 32.min(size.rows - 2)
            && x.abs_diff(size.cols.saturating_sub(x + cols)) <= 1
            && y.abs_diff(size.rows.saturating_sub(y + rows)) <= 1
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the wizard was never centered in {size:?}: {outer:#?}"
        );
        std::thread::park_timeout(std::time::Duration::from_millis(50));
    }
}

#[test]
fn wizard_resize_waits_for_the_server_to_recenter_the_pane() {
    use yinz_types::{
        data::PaneInfoRect,
        pane_size::Size,
        position::{Column, ColumnCount, Row, RowCount},
    };
    // The client can already display 120x40 while the server still reports the 80x24 layout.
    let mut observations = [(1, 1, 78, 22), (12, 4, 96, 32)].into_iter();
    wait_for_centered_wizard(
        Size {
            cols: 120,
            rows: 40,
        },
        || {
            let (x, y, cols, rows) = observations
                .next()
                .expect("centered in the second response");
            PaneInfoRect {
                x: Column::new(x),
                y: Row::new(y),
                columns: ColumnCount::new(cols),
                rows: RowCount::new(rows),
            }
        },
    );
    assert!(observations.next().is_none());
}

fn wizard_pane(yinz: &TestSession) -> yinz_types::data::PaneInfo {
    let (code, json) = yinz.run_cli_action_reporting(yinz_cli::args::CliAction::ListPanes {
        tab: false,
        command: false,
        state: true,
        geometry: true,
        all: true,
        json: true,
    });
    assert_eq!(code, 0, "{json}");
    let panes: Vec<yinz_types::data::PaneListEntry> = serde_json::from_str(&json).unwrap();
    panes
        .into_iter()
        .find(|pane| pane.pane_info.title.starts_with("First Run Setup Wizard"))
        .unwrap()
        .pane_info
}

fn resize_wizard(yinz: &TestSession) {
    for (cols, rows) in [
        (80, 24),
        (120, 40),
        (60, 20),
        (40, 12),
        (20, 8),
        (60, 20),
        (120, 40),
    ] {
        let size = yinz_types::pane_size::Size { cols, rows };
        yinz.resize(size);
        yinz.wait_until("resized wizard control and help", |grid| {
            grid.row_count() == rows
                && grid.styles.first().is_some_and(|row| row.len() == cols)
                && grid.contains("Enter")
        });
        assert_centered_wizard(yinz, size);
    }
}

#[test]
fn first_run_wizard_browses_selects_cancels_and_reopens_strider() {
    let config = tempfile::tempdir().unwrap();
    // The wizard starts from the session cwd, independently of its pane's cwd.
    let root = yinz_integration_tests::test_env::init().join("cwd");
    let project = root.join("chosen-project");
    std::fs::create_dir(&project).unwrap();
    let mut yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(NO_BACKGROUND_PLUGINS)
        .with_config_dir(config.path().to_owned())
        .with_layout(yinz_types::data::LayoutInfo::Stringified(format!(
            r#"layout {{
                pane
                floating_panes {{
                    pane cwd="{}" {{
                        plugin location="yinz:configuration" {{ is_setup_wizard "true"; }}
                    }}
                }}
            }}"#,
            root.display()
        )))
        .start_with_plugin_server(SHELL);
    yinz.wait_until("first-run preset wizard", |grid| grid.contains("Step 1/3"));
    assert_centered_wizard(&yinz, TERMINAL_SIZE);
    yinz.send_stdin(b"\x1b[B");
    resize_wizard(&yinz);
    // A deliberate move is reset by the next terminal resize.
    yinz.run_cli_action(yinz_cli::args::CliAction::MovePane {
        direction: Some(yinz_types::geometry::Direction::Right),
        pane_id: None,
    });
    resize_wizard(&yinz);
    yinz.send_stdin(b"\r");
    yinz.wait_until("first project form", |grid| {
        grid.contains("Choose your first project")
    });
    resize_wizard(&yinz);
    yinz.send_stdin(b"\tresize draft\t\t\t");
    yinz.send_stdin(b"\x06");
    yinz.wait_until("Strider folder browser", |grid| {
        grid.contains("chosen-project/") && grid.contains("Ctrl+Enter")
    });
    for (cols, rows) in [(60, 20), (40, 12), (120, 40)] {
        let size = yinz_types::pane_size::Size { cols, rows };
        yinz.resize(size);
        yinz.wait_until("browser remains active across resize", |grid| {
            let Some(entry_row) = grid.row_of_line("chosen-project/") else {
                return false;
            };
            // The client can replay the previous frame at the new grid size.
            // Wait for the four-row picker itself to fit the project above its footer.
            grid.row_count() == rows
                && (rows != 12 || grid.row_of_line("Ctrl+Enter") == Some(entry_row + 1))
        });
        assert_centered_wizard(&yinz, size);
    }
    yinz.send_stdin(b"chosen\r");
    yinz.wait_until("chosen folder opens", |grid| {
        grid.contains("chosen-project") && !grid.contains("chosen-project/")
    });
    yinz.send_stdin(b"\x1b[13;5u");
    yinz.wait_until("selection returns to wizard", |grid| {
        grid.contains("Choose your first project") && grid.contains("chosen-project")
    });
    yinz.send_stdin(b"\x06");
    yinz.wait_until("browser reopens at selected folder", |grid| {
        grid.contains("chosen-project") && grid.contains("Ctrl+Enter")
    });
    yinz.send_stdin(b"\x1b");
    yinz.wait_until("dismissal preserves selected path", |grid| {
        grid.contains("Choose your first project") && grid.contains("chosen-project")
    });
    resize_wizard(&yinz);
    yinz.wait_until("resizing preserves the project name draft", |grid| {
        grid.contains("resize draft")
    });
    yinz.send_stdin(b"\x06");
    yinz.wait_until("browser opens again after dismissal", |grid| {
        grid.contains("Ctrl+Enter")
    });
    yinz.send_stdin(b"\x1b");
    yinz.wait_until("wizard survives repeated browsing", |grid| {
        grid.contains("Choose your first project")
    });
    yinz.quit();
}

#[test]
fn first_run_wizard_renders_at_its_centered_size_before_any_terminal_resize() {
    let config = tempfile::tempdir().unwrap();
    let size = yinz_types::pane_size::Size { cols: 90, rows: 51 };
    let mut yinz = TestRunner::new(size)
        .with_config(NO_BACKGROUND_PLUGINS)
        .with_config_dir(config.path().to_owned())
        .with_layout(yinz_types::data::LayoutInfo::Stringified(
            "layout { pane; floating_panes { pane { plugin location=\"yinz:configuration\" { is_setup_wizard \"true\"; }; }; }; }".into()
        ))
        .start_with_plugin_server(SHELL);
    // The 32-row pane has a 30-row content area. Help belongs on its last row,
    // not the last row of the smaller rectangle used to allocate the pane.
    let top = (size.rows - 32) / 2;
    yinz.wait_until(
        "preset uses the final content size before resizing",
        |grid| grid.row_of_line("Enter") == Some(top + 30) && grid.contains("1. Default"),
    );
    assert_centered_wizard(&yinz, size);
    yinz.send_stdin(b"\r");
    let project = yinz.wait_until("project content before resizing", |grid| {
        grid.contains("Choose your first project")
    });
    let title = "Choose your first project";
    let title_row = project
        .text
        .lines()
        .find(|line| line.contains(title))
        .unwrap();
    let x = title_row[..title_row.find(title).unwrap()].chars().count();
    assert!(x.abs_diff(size.cols - x - title.len()) <= 1, "{project}");
    assert!(project.row_of_line(title).unwrap() > top + 5, "{project}");
    yinz.quit();
}
