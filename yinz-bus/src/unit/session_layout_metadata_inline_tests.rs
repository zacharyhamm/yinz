use super::*;
use yinz_types::command::PaneTarget;
use yinz_types::pane_size::PaneGeom;

fn make_command_pane(
    terminal_id: TerminalId,
    command: &str,
    args: Vec<&str>,
) -> PaneLayoutMetadata {
    let mut run_command = RunCommand::new(PathBuf::from(command));
    run_command.args = args.into_iter().map(|s| s.to_string()).collect();
    PaneLayoutMetadata::new(
        PaneId::Terminal(terminal_id),
        PaneGeom::default(),
        false,
        Some(Run::Command(run_command)),
        None,
        false,
        None,
        vec![],
        None,
        None,
    )
}

fn one_pane_session(pane: PaneLayoutMetadata, floating: bool) -> SessionLayoutMetadata {
    let mut metadata = SessionLayoutMetadata::new(Box::new(Layout {
        template: Some(Default::default()),
        ..Default::default()
    }));
    let (tiled, floats) = if floating {
        (vec![], vec![pane])
    } else {
        (vec![pane], vec![])
    };
    metadata.add_tab("session".into(), true, false, false, tiled, floats);
    metadata
}

#[test]
fn a_nonlocal_shell_needs_a_save_even_when_the_pane_count_is_unchanged() {
    for target in [
        PaneTarget::Local,
        PaneTarget::bubblewrap(Path::new("/repo")).unwrap(),
        PaneTarget::ssh("remote").unwrap(),
    ] {
        for floating in [false, true] {
            let mut pane = make_command_pane(TerminalId::new(1), "/bin/sh", vec![]);
            let Some(Run::Command(command)) = &mut pane.run else {
                unreachable!()
            };
            command.target = target.clone();
            let mut session = one_pane_session(pane, floating);
            session.update_default_shell("/bin/sh".into());
            assert_eq!(
                session.is_dirty(),
                !target.is_local(),
                "{target:?}, floating={floating}"
            );
        }
    }
}

#[test]
fn unchanged_shells_stay_clean_until_a_command_or_pane_changes() {
    for floating in [false, true] {
        let id = TerminalId::new(1);
        let shell = make_command_pane(id, "/bin/sh", vec![]);
        let mut session = one_pane_session(shell.clone(), floating);
        session.update_default_shell("/bin/sh".into());
        assert!(!session.is_dirty());
        session
            .update_terminal_commands(HashMap::from([(id, vec!["/bin/sh".into(), "-l".into()])]));
        assert!(session.is_dirty());
        session.update_terminal_commands(HashMap::from([(id, vec!["/bin/sh".into()])]));
        assert!(!session.is_dirty());
        session.tabs[0].tiled_panes.push(shell);
        assert!(session.is_dirty());
    }
}

#[test]
fn transient_ui_alone_does_not_trigger_a_session_save() {
    use yinz_types::data::PluginTag;
    use yinz_types::input::layout::RunPluginLocation;
    for name in ["session-manager", "plugin-manager", "configuration-manager"] {
        let shell = make_command_pane(TerminalId::new(1), "/bin/sh", vec![]);
        let mut session = one_pane_session(shell.clone(), false);
        session.update_default_shell("/bin/sh".into());
        let mut plugin = shell;
        plugin.id = PaneId::Plugin(PluginId::new(2));
        plugin.run = Some(Run::Plugin(RunPluginOrAlias::RunPlugin(RunPlugin {
            location: RunPluginLocation::Yinz(PluginTag::new(name)),
            ..Default::default()
        })));
        session.tabs[0].floating_panes.push(plugin);
        assert!(!session.is_dirty(), "{name}");
        session.tabs[0].floating_panes[0]
            .metadata
            .insert("project".into(), "work".into());
        assert!(session.is_dirty());
    }
}

#[test]
fn a_saved_ssh_login_shell_does_not_inherit_a_local_working_directory() {
    let mut remote = make_command_pane(TerminalId::new(1), "", vec![]);
    let Some(Run::Command(command)) = &mut remote.run else {
        unreachable!()
    };
    command.target = PaneTarget::ssh("remote").unwrap();
    command.remote_default_shell = true;
    let mut session = one_pane_session(remote, true);
    let local_id = TerminalId::new(2);
    let local = make_command_pane(local_id, "/bin/sh", vec![]);
    session.tabs[0].tiled_panes.push(local);
    session.update_default_shell("/bin/sh".into());
    session.update_terminal_cwds(HashMap::from([(local_id, "/local/repo".into())]));
    let (source, _) =
        yinz_session::session_serialization::serialize_session_layout(session.into()).unwrap();
    let layout = yinz_config::kdl::layout::from_kdl(&source, None, None, None).unwrap();
    let (_, _, floats) = &layout.tabs[0];
    let Some(Run::Command(command)) = &floats[0].run else {
        panic!("{source}")
    };
    assert!(command.is_remote_default_shell(), "{source}");
    assert_eq!(command.cwd, None, "{source}");
    assert!(source.contains("/local/repo"), "{source}");
}

#[test]
fn bubblewrap_commands_survive_running_metadata_and_session_roundtrip() {
    targeted_commands_round_trip(PaneTarget::bubblewrap(Path::new("/repo")).unwrap(), "bwrap");
}

#[test]
fn ssh_commands_survive_running_metadata_and_session_roundtrip() {
    targeted_commands_round_trip(PaneTarget::ssh("remote").unwrap(), "ssh");
}

fn targeted_commands_round_trip(target: PaneTarget, launcher: &str) {
    for (program, args) in [
        ("claude", vec!["--resume".into()]),
        ("/bin/sh", vec![]),
        ("nvim", vec!["notes.md".into()]),
    ] {
        for floating in [false, true] {
            let command = RunCommand {
                command: program.into(),
                args: args.clone(),
                hold_on_close: true,
                target: target.clone(),
                ..Default::default()
            };
            let mut pane = make_command_pane(TerminalId::new(1), "claude", vec![]);
            pane.run = Some(Run::Command(command.clone()));
            pane.geom.rows = yinz_types::pane_size::Dimension::fixed(10);
            pane.geom.cols = yinz_types::pane_size::Dimension::fixed(10);
            let mut metadata = one_pane_session(pane, floating);
            metadata.update_default_shell("/bin/sh".into());
            metadata.update_terminal_commands(HashMap::from([(
                TerminalId::new(1),
                vec![launcher.into(), "--args".into(), "17".into()],
            )]));
            metadata.update_default_editor(&Some("nvim".into()));
            metadata.detect_editor_panes();
            let pane = if floating {
                &metadata.tabs[0].floating_panes[0]
            } else {
                &metadata.tabs[0].tiled_panes[0]
            };
            assert_eq!(pane.run, Some(Run::Command(command.clone())));
            let (source, _) =
                yinz_session::session_serialization::serialize_session_layout(metadata.into())
                    .unwrap();
            let layout = yinz_config::kdl::layout::from_kdl(&source, None, None, None).unwrap();
            let (_, tiled, floats) = &layout.tabs[0];
            let mut panes = vec![tiled];
            let mut commands = floats
                .iter()
                .filter_map(|pane| pane.run.as_ref())
                .collect::<Vec<_>>();
            while let Some(pane) = panes.pop() {
                commands.extend(pane.run.as_ref());
                panes.extend(&pane.children);
            }
            let mut restored = command;
            restored.hold_on_start = true;
            assert!(commands.contains(&&Run::Command(restored)), "{source}");
        }
    }
}

fn make_edit_file_pane(
    terminal_id: TerminalId,
    path: &str,
    line_number: Option<usize>,
) -> PaneLayoutMetadata {
    PaneLayoutMetadata::new(
        PaneId::Terminal(terminal_id),
        PaneGeom::default(),
        false,
        Some(Run::EditFile(PathBuf::from(path), line_number, None)),
        None,
        false,
        None,
        vec![],
        None,
        None,
    )
}

fn session_with_editor(editor: &str, panes: Vec<PaneLayoutMetadata>) -> SessionLayoutMetadata {
    let mut meta = SessionLayoutMetadata {
        default_editor: Some(PathBuf::from(editor)),
        ..Default::default()
    };
    meta.add_tab("tab1".to_string(), true, false, false, panes, vec![]);
    meta
}

fn get_first_tiled_run(meta: &SessionLayoutMetadata) -> Option<&Run> {
    meta.tabs[0].tiled_panes[0].run.as_ref()
}

// detects_editor_pane_no_line_number: covered by the group-0 draw with
// with_line = false. The two line-number cases below are kept as the
// documentation of the two argument syntaxes.

#[test]
fn detects_editor_pane_with_line_number_vim_family() {
    let pane = make_command_pane(crate::TerminalId::new(1), "nvim", vec!["+50", "file.txt"]);
    let mut meta = session_with_editor("nvim", vec![pane]);
    meta.detect_editor_panes();
    assert_eq!(
        get_first_tiled_run(&meta),
        Some(&Run::EditFile(PathBuf::from("file.txt"), Some(50), None))
    );
}

#[test]
fn detects_editor_pane_with_line_number_helix() {
    let pane = make_command_pane(crate::TerminalId::new(1), "hx", vec!["file.txt:50"]);
    let mut meta = session_with_editor("hx", vec![pane]);
    meta.detect_editor_panes();
    assert_eq!(
        get_first_tiled_run(&meta),
        Some(&Run::EditFile(PathBuf::from("file.txt"), Some(50), None))
    );
}

// detects_editor_pane_helix_no_line_number: covered by the group-1 draw
// with with_line = false.

#[test]
fn skips_non_editor_command() {
    let pane = make_command_pane(
        crate::TerminalId::new(1),
        "grep",
        vec!["pattern", "file.txt"],
    );
    let mut meta = session_with_editor("nvim", vec![pane]);
    meta.detect_editor_panes();
    // Run::Command(grep ...) unchanged
    match get_first_tiled_run(&meta) {
        Some(Run::Command(rc)) => {
            assert_eq!(rc.command, PathBuf::from("grep"));
        },
        other => panic!("expected Command, got {:?}", other),
    }
}

#[test]
fn skips_editor_with_no_args() {
    let pane = make_command_pane(crate::TerminalId::new(1), "nvim", vec![]);
    let mut meta = session_with_editor("nvim", vec![pane]);
    meta.detect_editor_panes();
    match get_first_tiled_run(&meta) {
        Some(Run::Command(rc)) => {
            assert_eq!(rc.command, PathBuf::from("nvim"));
            assert!(rc.args.is_empty());
        },
        other => panic!("expected Command, got {:?}", other),
    }
}

#[test]
fn skips_editor_with_multiple_files() {
    let pane = make_command_pane(crate::TerminalId::new(1), "nvim", vec!["a.txt", "b.txt"]);
    let mut meta = session_with_editor("nvim", vec![pane]);
    meta.detect_editor_panes();
    match get_first_tiled_run(&meta) {
        Some(Run::Command(rc)) => {
            assert_eq!(rc.command, PathBuf::from("nvim"));
            assert_eq!(rc.args, vec!["a.txt", "b.txt"]);
        },
        other => panic!("expected Command, got {:?}", other),
    }
}

#[test]
fn detects_editor_matching_by_binary_name() {
    // configured as /usr/bin/nvim, running as nvim
    let pane = make_command_pane(crate::TerminalId::new(1), "nvim", vec!["file.txt"]);
    let mut meta = session_with_editor("/usr/bin/nvim", vec![pane]);
    meta.detect_editor_panes();
    assert_eq!(
        get_first_tiled_run(&meta),
        Some(&Run::EditFile(PathBuf::from("file.txt"), None, None))
    );
}

#[test]
fn does_not_affect_existing_edit_file_run() {
    let pane = make_edit_file_pane(crate::TerminalId::new(1), "file.txt", Some(10));
    let mut meta = session_with_editor("nvim", vec![pane]);
    meta.detect_editor_panes();
    assert_eq!(
        get_first_tiled_run(&meta),
        Some(&Run::EditFile(PathBuf::from("file.txt"), Some(10), None))
    );
}

// detects_vi_when_editor_is_vim and detects_nvim_when_editor_is_vi: the
// group-0 draw picks the configured editor and the pane's binary
// independently from {vi, vim, nvim}, so it produces both pairings. The
// negative case below stays - the generator never crosses the groups.

#[test]
fn does_not_cross_match_vim_with_emacs() {
    // configured as emacs, pane running vim — NOT cross-matched
    let pane = make_command_pane(crate::TerminalId::new(1), "vim", vec!["file.txt"]);
    let mut meta = session_with_editor("emacs", vec![pane]);
    meta.detect_editor_panes();
    match get_first_tiled_run(&meta) {
        Some(Run::Command(rc)) => assert_eq!(rc.command, PathBuf::from("vim")),
        other => panic!("expected Command, got {:?}", other),
    }
}

#[test]
fn list_clients_uses_the_focused_pane_on_the_visible_layer_of_each_tab() {
    let pane = |id, client, command| {
        let mut pane = make_command_pane(TerminalId::new(id), command, vec![]);
        pane.focused_clients.push(ClientId::new(client));
        pane
    };
    let mut session = SessionLayoutMetadata::default();
    session.add_tab(
        "first".into(),
        true,
        true,
        false,
        vec![pane(1, 2, "htop")],
        vec![pane(2, 2, "hidden")],
    );
    session.add_tab(
        "second".into(),
        false,
        false,
        false,
        vec![pane(3, 1, "covered")],
        vec![pane(4, 1, "vim")],
    );
    let rendered = session.list_clients_metadata();
    let rows: Vec<Vec<_>> = rendered
        .lines()
        .skip(1)
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert_eq!(
        rows,
        [["1", "terminal_4", "vim"], ["2", "terminal_1", "htop"]]
    );
}

#[test]
fn list_clients_header_lines_up_with_its_rows() {
    let clients = BTreeMap::from([(
        ClientId::new(1),
        ClientMetadata {
            pane_id: PaneId::Terminal(crate::TerminalId::new(2)),
            command: Some(Run::Command(RunCommand::new(PathBuf::from("htop")))),
        },
    )]);
    let rendered = ClientMetadata::render_many(clients, &None);
    let lines: Vec<&str> = rendered.lines().collect();
    let [header, row] = lines[..] else {
        panic!("expected a header and one row:\n{rendered}");
    };
    let column = |line: &str, cell: &str| {
        line.find(cell)
            .unwrap_or_else(|| panic!("{cell:?} missing from {line:?}"))
    };
    assert_eq!(
        column(header, "YINZ_PANE_ID"),
        column(row, "terminal_2"),
        "pane id column misaligned:\n{rendered}"
    );
    assert_eq!(
        column(header, "RUNNING_COMMAND"),
        column(row, "htop"),
        "running command column misaligned:\n{rendered}"
    );
}

// detects_hx_when_editor_is_helix: the group-1 draw pairs the configured
// editor and the pane binary independently across {hx, helix}.
//
// absolute_file_path_preserved: "/home/user/file.txt" is one of the
// generator's file_paths, drawn on every group.

mod props {
    use super::*;
    use hegel::generators;

    /// File paths a pane could plausibly have been launched on. None start
    /// with `-`, which `detect_editor_panes` treats as a flag rather than a
    /// file.
    fn file_paths() -> Vec<&'static str> {
        vec![
            "file.txt",
            "src/main.rs",
            "/home/user/file.txt",
            "/tmp/a.log",
            "a-b.txt",
            "x",
            "Cargo.toml",
            "./relative.rs",
        ]
    }

    /// Paths that themselves contain a `:`, so that appending `:N` for
    /// helix produces more than one colon. The parser splits on the *last*
    /// one; these are what make that distinguishable from the first.
    fn file_paths_with_colons() -> Vec<&'static str> {
        vec!["weird:name.txt", "a:b:c.rs", "/tmp/ns:1/file.txt", "x:9"]
    }

    /// A command invocation `detect_editor_panes` must turn into an
    /// `EditFile` run, as `(configured editor, pane command, args, expected
    /// path, expected line)`.
    ///
    /// The three groups mirror the three ways the function decides a pane
    /// is an editor: the vi/vim/nvim lineage and the helix pair each
    /// cross-match within themselves, everything else has to match its own
    /// binary name exactly. Which argument syntax is legal depends on the
    /// *pane's* binary, not the configured one - `vi` is outside
    /// `is_vim_family`, so it never gets the `+N` form.
    #[hegel::composite]
    fn editor_invocation(
        tc: &hegel::TestCase,
    ) -> (String, String, Vec<String>, PathBuf, Option<usize>) {
        let line = tc.draw(generators::integers::<usize>().max_value(999_999));
        let group = tc.draw(generators::integers::<u8>().max_value(2));
        let (configured, command) = match group {
            0 => {
                let lineage = vec!["vi", "vim", "nvim"];
                (
                    tc.draw(generators::sampled_from(lineage.clone())),
                    tc.draw(generators::sampled_from(lineage)),
                )
            },
            1 => {
                let helix = vec!["hx", "helix"];
                (
                    tc.draw(generators::sampled_from(helix.clone())),
                    tc.draw(generators::sampled_from(helix)),
                )
            },
            _ => {
                let solo = tc.draw(generators::sampled_from(vec!["emacs", "nano", "kak"]));
                (solo, solo)
            },
        };

        let is_vim_family = matches!(command, "vim" | "nvim" | "emacs" | "nano" | "kak");
        let is_helix = matches!(command, "hx" | "helix");
        let with_line = tc.draw(generators::booleans());

        // Only the helix `file:N` form can carry a colon in the path: for
        // everything else the path is passed through untouched, so a colon
        // would add nothing.
        let file = if with_line && is_helix && tc.draw(generators::booleans()) {
            tc.draw(generators::sampled_from(file_paths_with_colons()))
        } else {
            tc.draw(generators::sampled_from(file_paths()))
        };

        let (args, expected_line) = if with_line && is_vim_family {
            (vec![format!("+{}", line), file.to_string()], Some(line))
        } else if with_line && is_helix {
            (vec![format!("{}:{}", file, line)], Some(line))
        } else {
            (vec![file.to_string()], None)
        };

        (
            configured.to_string(),
            command.to_string(),
            args,
            PathBuf::from(file),
            expected_line,
        )
    }

    #[hegel::test]
    fn any_known_editor_invocation_becomes_an_edit_file_run(tc: hegel::TestCase) {
        let (configured, command, args, path, line) = tc.draw(editor_invocation());
        let pane = make_command_pane(
            crate::TerminalId::new(1),
            &command,
            args.iter().map(|s| s.as_str()).collect(),
        );
        let mut meta = session_with_editor(&configured, vec![pane]);
        meta.detect_editor_panes();
        assert_eq!(
            get_first_tiled_run(&meta),
            Some(&Run::EditFile(path.clone(), line, None)),
            "editor {:?} running {:?} {:?} did not become EditFile({:?}, {:?})",
            configured,
            command,
            args,
            path,
            line
        );
    }

    /// `detect_editor_panes` mutates the metadata in place, so running it
    /// again on its own output must be a no-op - the second pass sees an
    /// `EditFile` run rather than a `Command` and has to leave it alone.
    #[hegel::test]
    fn detecting_editor_panes_twice_changes_nothing(tc: hegel::TestCase) {
        let (configured, command, args, _, _) = tc.draw(editor_invocation());
        let pane = make_command_pane(
            crate::TerminalId::new(1),
            &command,
            args.iter().map(|s| s.as_str()).collect(),
        );
        let mut meta = session_with_editor(&configured, vec![pane]);
        meta.detect_editor_panes();
        let after_once = get_first_tiled_run(&meta).cloned();
        meta.detect_editor_panes();
        assert_eq!(
            get_first_tiled_run(&meta),
            after_once.as_ref(),
            "second detect_editor_panes changed {:?} {:?}",
            command,
            args
        );
    }

    /// Commands that are not the configured editor keep their `Run::Command`
    /// verbatim. Cross-matching is deliberately narrow, so e.g. an `emacs`
    /// pane under a `vim` config must not be rewritten.
    #[hegel::test]
    fn a_non_editor_command_is_never_rewritten(tc: hegel::TestCase) {
        let configured = tc.draw(generators::sampled_from(vec![
            "vim", "nvim", "vi", "hx", "helix", "emacs",
        ]));
        let command = tc.draw(generators::sampled_from(vec![
            "grep", "cat", "tail", "ls", "cargo", "git", "bash",
        ]));
        let file = tc.draw(generators::sampled_from(file_paths()));

        let pane = make_command_pane(crate::TerminalId::new(1), command, vec![file]);
        let mut meta = session_with_editor(configured, vec![pane]);
        meta.detect_editor_panes();

        match get_first_tiled_run(&meta) {
            Some(Run::Command(run_command)) => {
                assert_eq!(run_command.command, PathBuf::from(command));
                assert_eq!(run_command.args, vec![file.to_string()]);
            },
            other => panic!(
                "{:?} under editor {:?} became {:?}",
                command, configured, other
            ),
        }
    }
}

#[test]
fn shell_launched_cursor_metadata_restores_conversation() {
    let cwd = tempfile::tempdir().unwrap();
    let agent: ResumableAgent = serde_json::from_value(serde_json::json!({
        "kind": "cursor", "state": "Busy", "session_id": "conversation"
    }))
    .unwrap();
    for run in [None, Some(Run::Cwd(cwd.path().to_path_buf()))] {
        let expected_cwd = run.as_ref().and_then(Run::get_cwd);
        let mut pane = make_command_pane(TerminalId::new(1), "", vec![]);
        pane.run = run;
        let pane = pane.with_resumable_agent(Some(agent.clone()));
        let Some(Run::Command(mut command)) = pane.run else {
            panic!("expected saved command")
        };
        assert_eq!(command.command, PathBuf::from("cursor-agent"));
        assert_eq!(command.cwd, expected_cwd);
        assert_eq!(command.resume_agent.as_deref(), Some(&agent));
        yinz_agent_runtime::restart::restore_command(
            &mut command,
            &yinz_runtime::RuntimePaths::from_process()
                .unwrap()
                .agent_environment(),
        )
        .unwrap();
        assert_eq!(command.args, ["--resume", "conversation"]);
    }
}

#[test]
fn agent_without_a_session_keeps_the_saved_command() {
    for session in [serde_json::Value::Null, serde_json::json!("  ")] {
        let agent: ResumableAgent = serde_json::from_value(serde_json::json!({
            "kind": "claude", "state": "Busy", "session_id": session
        }))
        .unwrap();
        let pane = make_command_pane(TerminalId::new(1), "claude", vec!["task"]);
        let expected = pane.run.clone();
        assert_eq!(pane.with_resumable_agent(Some(agent)).run, expected);
    }
}

#[test]
fn remote_shell_agent_metadata_serializes_its_command() {
    let agent: ResumableAgent = serde_json::from_value(serde_json::json!({
        "kind": "cursor", "state": "Busy", "session_id": "conversation"
    }))
    .unwrap();
    let mut pane = make_command_pane(TerminalId::new(1), "", vec![]);
    pane.run = Some(Run::Command(RunCommand {
        target: yinz_types::command::PaneTarget::Ssh {
            host: "remote".into(),
        },
        remote_default_shell: true,
        ..Default::default()
    }));
    let Some(Run::Command(command)) = pane.with_resumable_agent(Some(agent)).run else {
        panic!("expected saved command")
    };
    assert_eq!(command.command, PathBuf::from("cursor-agent"));
    assert!(!command.is_remote_default_shell());
}

fn agent_in_state(state: &str) -> ResumableAgent {
    serde_json::from_value(serde_json::json!({
        "kind": "claude", "state": state, "session_id": "conversation"
    }))
    .unwrap()
}

fn restored_agent_pane() -> PaneLayoutMetadata {
    let mut pane = make_command_pane(TerminalId::new(1), "claude", vec!["--resume", "old"]);
    if let Some(Run::Command(command)) = pane.run.as_mut() {
        command.resume_agent = Some(Box::new(agent_in_state("Busy")));
    }
    pane
}

fn resume_agent_of(pane: PaneLayoutMetadata) -> Option<ResumableAgent> {
    match pane.run {
        Some(Run::Command(command)) => command.resume_agent.map(|saved| *saved),
        run => panic!("expected a command, got {run:?}"),
    }
}

#[test]
fn only_a_running_agent_is_saved_for_resume() {
    for state in ["Busy", "Waiting", "Idle"] {
        let agent = agent_in_state(state);
        let pane = make_command_pane(TerminalId::new(1), "claude", vec![]);
        assert_eq!(
            resume_agent_of(pane.with_resumable_agent(Some(agent.clone()))),
            Some(agent),
            "{state}"
        );
    }
    let agent = agent_in_state("Exited");
    let pane = make_command_pane(TerminalId::new(1), "claude", vec![]);
    assert_eq!(
        resume_agent_of(pane.with_resumable_agent(Some(agent))),
        None
    );
}

#[test]
fn restored_pane_whose_agent_stopped_forgets_the_record_it_started_from() {
    let exited = agent_in_state("Exited");
    assert_eq!(
        resume_agent_of(restored_agent_pane().with_resumable_agent(Some(exited))),
        None
    );
    assert_eq!(
        resume_agent_of(restored_agent_pane().with_resumable_agent(None)),
        None
    );
}

#[test]
fn restored_pane_follows_the_conversation_its_agent_moved_to() {
    let mut moved = agent_in_state("Idle");
    moved.agent.session_id = Some("new".to_owned());
    assert_eq!(
        resume_agent_of(restored_agent_pane().with_resumable_agent(Some(moved.clone()))),
        Some(moved)
    );
}

#[test]
fn dumped_pane_has_no_record_and_reports_its_discovered_command() {
    let pane = restored_agent_pane().without_resume_agent();
    let mut metadata = SessionLayoutMetadata::default();
    metadata.add_tab("tab".to_owned(), true, false, false, vec![pane], vec![]);
    metadata.update_terminal_commands(HashMap::from([(
        TerminalId::new(1),
        vec!["claude".to_owned(), "--discovered".to_owned()],
    )]));
    let run = metadata.tabs[0].tiled_panes[0].run.clone();
    let Some(Run::Command(command)) = run else {
        panic!("expected a command")
    };
    assert_eq!(command.resume_agent, None);
    assert_eq!(command.args, ["--discovered"]);
}

#[test]
fn saved_agent_command_keeps_the_provider_environment_it_was_launched_with() {
    use yinz_types::agent::provider::{with_snapshot, AgentProvider};
    let provider: AgentProvider = serde_json::from_value(serde_json::json!({
        "kind": "env-agent", "executable": "env-agent",
        "launch": {
            "model_env": {"AGENT_MODEL": "{value}"},
            "effort_env": {"high": {"AGENT_EFFORT": "{value}"}}
        }
    }))
    .unwrap();
    let words =
        |words: &[&str]| -> Vec<String> { words.iter().map(|&word| word.to_owned()).collect() };
    let saved = |launched: &[&str], running: &[&str]| {
        let mut pane = make_command_pane(TerminalId::new(1), launched[0], vec![]);
        pane.run = Some(Run::Command(RunCommand {
            command: launched[0].into(),
            args: words(&launched[1..]),
            ..Default::default()
        }));
        let mut metadata = one_pane_session(pane, false);
        metadata.update_terminal_commands(HashMap::from([(TerminalId::new(1), words(running))]));
        let Some(Run::Command(command)) = metadata.tabs[0].tiled_panes[0].run.clone() else {
            panic!("expected a command")
        };
        let mut saved = vec![command.command.to_str().unwrap().to_owned()];
        saved.extend(command.args);
        saved
    };
    with_snapshot(&[provider], || {
        let launched = [
            "env",
            "AGENT_EFFORT=high",
            "AGENT_MODEL=one two",
            "TOKEN=private",
            "env-agent",
            "--prompt",
        ];
        // Only declared variables reach the file. Saving the restored command changes nothing.
        let kept = [
            "env",
            "AGENT_EFFORT=high",
            "AGENT_MODEL=one two",
            "/bin/env-agent",
            "--now",
        ];
        let running = ["/bin/env-agent", "--now"];
        assert_eq!(saved(&launched, &running), kept);
        assert_eq!(saved(&kept, &running), kept);
        assert_eq!(saved(&kept, &kept), kept);
        assert_eq!(saved(&launched, &["vim", "file"]), ["vim", "file"]);
        assert_eq!(saved(&["env-agent"], &running), running);
    });
}

#[test]
fn editor_commands_with_flags_are_not_rewritten_as_filenames() {
    for (editor, args) in [
        ("hx", vec!["--health"]),
        ("nvim", vec!["+terminal"]),
        ("vim", vec!["+4", "-R"]),
        ("helix", vec!["-"]),
    ] {
        let pane = make_command_pane(crate::TerminalId::new(1), editor, args.clone());
        let mut session = session_with_editor(editor, vec![pane]);
        session.detect_editor_panes();
        assert!(
            matches!(get_first_tiled_run(&session), Some(Run::Command(command)) if command.args == args)
        );
    }
}

#[test]
fn saved_ssh_templates_do_not_pick_up_a_local_directory_before_their_first_launch() {
    let id = TerminalId::new(1);
    let source = r#"layout {
        new_tab_template {
            pane ssh="host"
            pane command="local" cwd="src"
            floating_panes { pane command="git" ssh="host" cwd="work"; }
        }
        tab { pane; }
    }"#;
    let layout = yinz_config::kdl::layout::from_kdl(source, None, None, None).unwrap();
    let mut session = SessionLayoutMetadata::new(Box::new(layout));
    session.add_tab(
        "local".into(),
        true,
        false,
        false,
        vec![make_command_pane(id, "sh", vec![])],
        vec![],
    );
    session.set_layout_dirs(Path::new("/server"), Some(Path::new("startup")));
    session.update_terminal_cwds(HashMap::from([(id, "/local/repo".into())]));
    let (saved, _) =
        yinz_session::session_serialization::serialize_session_layout(session.into()).unwrap();
    let restored = yinz_config::kdl::layout::from_kdl(&saved, None, None, None).unwrap();
    let (tiled, floating) = restored.template.unwrap();
    assert_eq!(
        tiled.children[0].run.as_ref().unwrap().get_cwd(),
        None,
        "{saved}"
    );
    assert_eq!(
        tiled.children[1].run.as_ref().unwrap().get_cwd(),
        Some("/server/startup/src".into()),
        "{saved}"
    );
    assert_eq!(
        floating[0].run.as_ref().unwrap().get_cwd(),
        Some("work".into()),
        "{saved}"
    );
    assert!(saved.contains("/local/repo"), "{saved}");
}

#[test]
fn ssh_swap_steps_are_independent_of_live_local_directories() {
    for step in [
        r#"swap_tiled_layout { tab { pane { pane ssh="host"; }; }; }"#,
        r#"swap_floating_layout { floating_panes { pane ssh="host"; }; }"#,
    ] {
        let source = format!("layout {{ {step}; tab {{ pane; }}; }}");
        let layout = yinz_config::kdl::layout::from_kdl(&source, None, None, None).unwrap();
        let mut session = SessionLayoutMetadata::new(Box::new(layout));
        let id = TerminalId::new(1);
        session.add_tab(
            "local".into(),
            true,
            false,
            false,
            vec![make_command_pane(id, "sh", vec![])],
            vec![],
        );
        session.update_terminal_cwds(HashMap::from([(id, "/local".into())]));
        assert_eq!(session.global_cwd, None);
        let (saved, _) =
            yinz_session::session_serialization::serialize_session_layout(session.into()).unwrap();
        let restored = yinz_config::kdl::layout::from_kdl(&saved, None, None, None).unwrap();
        let mut runs = restored
            .swap_tiled_layouts
            .iter()
            .flat_map(|(steps, _)| {
                steps
                    .values()
                    .flat_map(TiledPaneLayout::extract_run_instructions)
            })
            .flatten()
            .collect::<Vec<_>>();
        runs.extend(
            restored
                .swap_floating_layouts
                .iter()
                .flat_map(|(steps, _)| {
                    steps.values().flatten().filter_map(|pane| pane.run.clone())
                }),
        );
        assert_eq!(runs.len(), 1, "{saved}");
        assert!(runs[0].is_remote());
        assert_eq!(runs[0].get_cwd(), None, "{saved}");
    }
}
