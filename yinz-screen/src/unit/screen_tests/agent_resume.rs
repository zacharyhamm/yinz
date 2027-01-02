//! Which layouts carry an agent to resume: a saved session's, and only for an agent still running.

use super::*;
use yinz_types::agent::AgentInfo;
use yinz_types::internal_ids::TabId;
use yinz_types::session_manifest::PaneLayoutManifest;

const TAB: TabId = TabId::new(0);
const PANE: PaneId = PaneId::Terminal(TerminalId::new(1));

fn screen_with_agent(state: &str) -> Screen {
    let mut screen = create_new_screen(
        Size {
            cols: 120,
            rows: 40,
        },
        true,
        true,
    );
    new_tab(&mut screen, 1, TAB);
    let agent: AgentInfo = serde_json::from_value(serde_json::json!({
        "kind": "claude", "state": state, "session_id": "conversation"
    }))
    .unwrap();
    screen
        .core
        .tabs
        .get_mut(&TAB)
        .unwrap()
        .set_pane_agent(PANE, Some(agent));
    screen
}

fn serialized(metadata: crate::session_layout_metadata::SessionLayoutMetadata) -> String {
    yinz_session::session_serialization::serialize_session_layout(metadata.into())
        .unwrap()
        .0
}

#[test]
fn only_a_saved_session_carries_a_running_agent() {
    use yinz_types::agent::AgentSettings;
    let mut screen = screen_with_agent("Busy");
    let term = screen
        .core
        .tabs
        .get_mut(&TAB)
        .unwrap()
        .get_terminal_mut(PANE)
        .unwrap();
    term.set_launch_settings(AgentSettings::new(Some("opus"), Some("high")));
    term.update_agent_settings(&AgentSettings::new(None, Some("low")));
    let saved = saved_agent(&screen).unwrap();
    assert_eq!(saved.agent.session_id.as_deref(), Some("conversation"));
    assert_eq!(saved.launch_settings.summary(), "opus · high");
    let dump = serialized(screen.get_layout_metadata(None, None));
    assert!(!dump.contains("launch_settings"));
    assert!(!dump.contains("conversation"));
    assert!(!serialized(screen.get_layout_metadata(None, Some(TAB))).contains("conversation"));
}

#[test]
fn saved_session_leaves_an_exited_agent_behind() {
    let screen = screen_with_agent("Exited");
    assert!(!serialized(screen.session_save_layout_metadata(None)).contains("conversation"));
}

#[test]
fn warp_manifest_gains_no_record_for_a_live_agent() {
    let screen = screen_with_agent("Busy");
    let crate::screen::TabLayoutPanes { tiled, .. } = screen.tab_panes_for_layout(
        TAB,
        &screen.core.tabs[&TAB],
        false,
        crate::screen::LayoutPurpose::Warp,
    );
    let (_, pane) = tiled.into_iter().find(|(id, _)| *id == PANE).unwrap();
    let manifest: PaneLayoutManifest = pane.into();
    assert!(!matches!(
        manifest.run,
        Some(Run::Command(RunCommand {
            resume_agent: Some(_),
            ..
        }))
    ));
}

/// Claude keeps a conversation under the folder it was started in, and finds it from there or from
/// the same Git repository only. The agent can move to another folder while it works, and its
/// hooks then name that folder.
#[test]
fn a_restored_agent_resumes_in_the_folder_where_its_conversation_started() {
    use crate::hook_fixtures::flat_hook;
    use crate::screen::thread_main::apply_queued_agent_report;
    use serde_json::json;
    use yinz_types::agent::report::{AgentReport, AgentReportState};
    use yinz_types::agent::{hook_outcome, AgentEvent, HookOutcome};

    let dir = tempfile::tempdir().unwrap();
    let start = dir.path().canonicalize().unwrap().join("project");
    let moved = start.join("crates/inner");
    std::fs::create_dir_all(&moved).unwrap();
    let env = yinz_agent_runtime::AgentEnvironment {
        socket_dir: dir.path().join("run"),
        log_dir: dir.path().join("log"),
        log_file: dir.path().join("log/yinz.log"),
        xdg_data_dir: dir.path().join("data"),
        server_binary: None,
        ensure_secure_dir: |_| Ok(()),
    };

    let mut screen = create_new_screen(
        Size {
            cols: 120,
            rows: 40,
        },
        true,
        true,
    );
    new_tab(&mut screen, 1, TAB);
    for (name, session, cwd) in [
        ("SessionStart", "earlier", &start),
        ("Stop", "earlier", &moved),
        // `/clear` starts another conversation, in the folder of the process again.
        ("SessionEnd", "earlier", &moved),
        ("SessionStart", "conversation", &start),
        ("UserPromptSubmit", "conversation", &start),
        ("PostToolUse", "conversation", &moved),
        ("Stop", "conversation", &moved),
    ] {
        let hook = flat_hook(json!({
            "hook_event_name": name, "session_id": session, "cwd": cwd,
        }));
        let state = match hook_outcome("claude", &hook) {
            HookOutcome::Reported(agent) => AgentReportState::Set(agent),
            HookOutcome::Ended => AgentReportState::Clear,
            HookOutcome::Nothing => AgentReportState::Unchanged,
        };
        let event = AgentEvent::from_hook(
            "claude",
            TerminalId::new(1),
            &hook,
            serde_json::to_string(&hook).unwrap(),
        );
        let report = AgentReport {
            report_id: "00000000-0000-4000-8000-000000000001".into(),
            pane_id: PANE,
            state,
            event: Some(event),
            trace: false,
            process_id: yinz_types::internal_ids::ProcessId::new(42),
            kind: "claude".into(),
        };
        apply_queued_agent_report(&mut screen, &report, std::time::Instant::now()).unwrap();
    }

    let saved = serialized(screen.session_save_layout_metadata(None));
    let layout = yinz_config::kdl::layout::from_kdl(&saved, None, None, None).unwrap();
    let mut command = layout
        .tabs
        .iter()
        .flat_map(|(_, tiled, _)| tiled.extract_run_instructions())
        .find_map(|run| match run {
            Some(Run::Command(command)) if command.resume_agent.is_some() => Some(command),
            _ => None,
        })
        .expect("the saved session carries the agent");
    yinz_agent_runtime::restart::restore_command(&mut command, &env).unwrap();
    assert!(command.args.contains(&"conversation".to_owned()));
    assert_eq!(command.cwd.as_deref(), Some(start.as_path()), "{saved}");
}

fn record(session: &str, cwd: &str) -> AgentInfo {
    serde_json::from_value(serde_json::json!({
        "kind": "claude", "state": "Busy", "session_id": session, "cwd": cwd
    }))
    .unwrap()
}

fn saved_agent(screen: &Screen) -> Option<Box<yinz_types::input::command::ResumableAgent>> {
    let saved = serialized(screen.session_save_layout_metadata(None));
    let layout = yinz_config::kdl::layout::from_kdl(&saved, None, None, None).unwrap();
    layout
        .tabs
        .iter()
        .flat_map(|(_, tiled, _)| tiled.extract_run_instructions())
        .find_map(|run| match run {
            Some(Run::Command(command)) => command.resume_agent,
            _ => None,
        })
}

/// The folder in which a resurrection would resume the agent of [`PANE`].
fn saved_cwd(screen: &Screen) -> Option<String> {
    saved_agent(screen)?.agent.cwd
}

fn restarted(
    command_cwd: Option<&str>,
    start_is_known: bool,
    session: yinz_types::agent::control::AgentRestartSession,
) -> Screen {
    let mut screen = screen_with_agent("Busy");
    let tab = screen.core.tabs.get_mut(&TAB).unwrap();
    tab.set_pane_agent(PANE, Some(record("earlier", "/elsewhere")));
    tab.set_pane_agent(PANE, Some(record("started", "/proj")));
    tab.set_pane_agent(PANE, Some(record("started", "/proj/sub")));
    let command = RunCommand {
        command: "claude".into(),
        cwd: command_cwd.map(Into::into),
        hold_on_close: true,
        ..Default::default()
    };
    tab.hold_pane(PANE, Some(0), false, command);
    if !start_is_known {
        let term = tab.get_pane_with_id_mut(PANE).unwrap().terminal_mut();
        term.unwrap().set_agent_start_cwd(None);
    }
    screen
        .restart_agent_pane(PANE, None, session, None)
        .unwrap();
    screen
}

#[test]
fn a_resume_restart_keeps_the_folder_where_the_conversation_started() {
    use yinz_types::agent::control::AgentRestartSession;
    for command_cwd in [None, Some("/proj"), Some("/launch")] {
        let mut screen = restarted(command_cwd, true, AgentRestartSession::Resume);
        assert_eq!(
            saved_cwd(&screen).as_deref(),
            Some("/proj"),
            "{command_cwd:?}"
        );
        for (session, cwd, saved) in [
            ("started", "/proj", "/proj"),
            ("started", "/proj/sub", "/proj"),
            ("cleared", "/next", "/next"),
        ] {
            let tab = screen.core.tabs.get_mut(&TAB).unwrap();
            tab.set_pane_agent(PANE, Some(record(session, cwd)));
            assert_eq!(
                saved_cwd(&screen).as_deref(),
                Some(saved),
                "{command_cwd:?} {cwd}"
            );
        }
    }
}

#[test]
fn a_fresh_restart_forgets_the_folder_where_the_conversation_started() {
    use yinz_types::agent::control::AgentRestartSession;
    for session in ["new", "started"] {
        let mut screen = restarted(None, true, AgentRestartSession::Fresh);
        let tab = screen.core.tabs.get_mut(&TAB).unwrap();
        tab.set_pane_agent(PANE, Some(record(session, "/other")));
        assert_eq!(saved_cwd(&screen).as_deref(), Some("/other"), "{session}");
    }
}

#[test]
fn a_resume_restart_does_not_guess_an_unknown_start_folder() {
    use yinz_types::agent::control::AgentRestartSession;
    let mut screen = restarted(None, false, AgentRestartSession::Resume);
    let tab = screen.core.tabs.get_mut(&TAB).unwrap();
    tab.set_pane_agent(PANE, Some(record("started", "/proj")));
    assert_eq!(saved_cwd(&screen).as_deref(), Some("/proj"));
}

#[test]
fn a_saved_agent_starts_in_its_first_folder_while_the_pane_shows_the_current_one() {
    let mut screen = screen_with_agent("Busy");
    for (session, cwd, saved) in [
        ("first", "/proj", "/proj"),
        ("first", "/proj/sub", "/proj"),
        ("second", "/proj/sub", "/proj/sub"),
        ("second", "/proj", "/proj/sub"),
    ] {
        let tab = screen.core.tabs.get_mut(&TAB).unwrap();
        tab.set_pane_agent(PANE, Some(record(session, cwd)));
        let shown = screen.get_pane_info(PANE).unwrap().process.agent.unwrap();
        assert_eq!(shown.cwd.as_deref(), Some(cwd));
        assert_eq!(
            saved_cwd(&screen).as_deref(),
            Some(saved),
            "{session} {cwd}"
        );
    }
}

/// The destination first sees the conversation in the folder that the agent moved to.
#[test]
fn a_warped_agent_is_saved_with_the_folder_where_its_conversation_started() {
    for knows_the_field in [true, false] {
        let mut source = screen_with_agent("Busy");
        let tab = source.core.tabs.get_mut(&TAB).unwrap();
        tab.set_pane_agent(PANE, Some(record("started", "/proj")));
        tab.set_pane_agent(PANE, Some(record("started", "/proj/sub")));
        let settings = yinz_types::agent::AgentSettings::new(Some("opus"), None);
        tab.get_terminal_mut(PANE)
            .unwrap()
            .update_agent_settings(&settings);
        let handoff = source.capture_agent_tracking(PANE).unwrap();
        let mut sent = serde_json::to_value(&handoff).unwrap();
        assert_eq!(sent["agent_start_cwd"], "/proj");
        if !knows_the_field {
            let fields = sent.as_object_mut().unwrap();
            fields.remove("agent_start_cwd");
            fields.remove("agent_settings");
        }
        let received = serde_json::from_value(sent).unwrap();

        let mut destination = screen_with_agent("Busy");
        let staged = (Some(handoff.agent), Some(received), Default::default());
        destination.agents.stage_transfer_identity(PANE, staged);
        assert!(destination.restore_staged_transfer_state(PANE));
        assert_eq!(
            destination
                .get_pane_info(PANE)
                .unwrap()
                .process
                .agent_settings,
            if knows_the_field {
                settings
            } else {
                Default::default()
            }
        );
        // Without the field the start is unknown, and the saved folder follows the hooks.
        for (cwd, followed) in [("/proj/sub", "/proj/sub"), ("/proj/deeper", "/proj/deeper")] {
            let tab = destination.core.tabs.get_mut(&TAB).unwrap();
            tab.set_pane_agent(PANE, Some(record("started", cwd)));
            let expected = if knows_the_field { "/proj" } else { followed };
            assert_eq!(saved_cwd(&destination).as_deref(), Some(expected), "{cwd}");
        }
    }
}

#[test]
fn saved_and_dumped_layouts_keep_tiled_panes_excluded_from_sync() {
    let mut screen = create_new_screen(
        Size {
            cols: 120,
            rows: 40,
        },
        true,
        true,
    );
    new_tab(&mut screen, 1, TAB);
    screen
        .core
        .tabs
        .get_mut(&TAB)
        .unwrap()
        .get_pane_with_id_mut(PANE)
        .unwrap()
        .set_exclude_from_sync(true);
    for metadata in [
        screen.session_save_layout_metadata(None),
        screen.get_layout_metadata(None, None),
    ] {
        let source = serialized(metadata);
        let layout = yinz_config::kdl::layout::from_kdl(&source, None, None, None).unwrap();
        assert_eq!(
            layout.tabs[0].1.children[0].exclude_from_sync,
            Some(true),
            "{source}"
        );
    }
}

#[test]
fn restored_hidden_floating_exclusion_blocks_synchronized_keys_and_paste() {
    let size = Size {
        cols: 120,
        rows: 40,
    };
    let client = ClientId::new(1);
    let mut screen = create_new_screen(size, true, true);
    new_tab(&mut screen, 1, TAB);
    let tab = screen.get_active_tab_mut(client).unwrap();
    let excluded = PaneId::Terminal(TerminalId::new(2));
    tab.horizontal_split(excluded, None, None, client, None, None)
        .unwrap();
    tab.get_pane_with_id_mut(excluded)
        .unwrap()
        .set_exclude_from_sync(true);
    tab.toggle_pane_embed_or_floating(client).unwrap();
    assert!(tab.pane_id_is_floating(&excluded));
    tab.hide_floating_panes();

    for metadata in [
        screen.session_save_layout_metadata(None),
        screen.get_layout_metadata(None, None),
    ] {
        let source = serialized(metadata);
        let mut layout = yinz_config::kdl::layout::from_kdl(&source, None, None, None).unwrap();
        let (_, tiled, floating) = layout.tabs.remove(0);
        assert_eq!(floating.len(), 1);
        assert_eq!(floating[0].exclude_from_sync, Some(true), "{source}");
        let (mut restored, capture) = create_new_screen_with_forward_capture(size);
        restored
            .new_tab(TAB, (vec![], vec![]), None, Some(client))
            .unwrap();
        restored
            .apply_layout(
                tiled,
                floating,
                vec![(TerminalId::new(10), None)],
                vec![(TerminalId::new(11), None)],
                HashMap::new(),
                TAB,
                true,
                client,
                None,
            )
            .unwrap();
        let tab = restored.get_active_tab_mut(client).unwrap();
        tab.hide_floating_panes();
        let hidden = PaneId::Terminal(TerminalId::new(11));
        assert!(tab.pane_id_is_floating(&hidden));
        assert!(tab.get_pane_with_id(hidden).unwrap().exclude_from_sync());
        tab.toggle_sync_panes_is_active();
        capture.pty_writer_rx.try_iter().for_each(drop);
        restored
            .write_character(None, b"k".to_vec(), false, client, &HashMap::new(), None)
            .unwrap();
        restored
            .paste_from_client("paste".into(), client, None)
            .unwrap();
        let writes: Vec<_> = capture
            .pty_writer_rx
            .try_iter()
            .filter_map(|(event, _)| match event {
                PtyWriteInstruction::Write(bytes, id, _) => Some((id, bytes)),
                _ => None,
            })
            .collect();
        assert_eq!(
            writes,
            [
                (TerminalId::new(10), b"k".to_vec()),
                (TerminalId::new(10), b"paste".to_vec())
            ]
        );
    }
}

#[test]
fn restored_template_uses_startup_base_once_for_the_next_tab() {
    for cwd in [None, Some("/base"), Some("base")] {
        check_restored_template(cwd.map(Path::new));
    }
}

fn check_restored_template(cwd: Option<&Path>) {
    use crate::screen::thread_main::{process_instruction, EventLoopState};
    use yinz_bus::screen::{InitialTab, InitialTabOrigin};

    let source = r#"layout cwd="work" {
        default_tab_template {
            children
            floating_panes { pane { plugin location="yinz:strider" cwd="files"; }; }
        }
        tab
    }"#;
    let (mut screen, _capture) = create_new_screen_with_theme_capture(Size {
        cols: 120,
        rows: 40,
    });
    let client = ClientId::new(1);
    let mut layout = yinz_config::kdl::layout::from_kdl(source, None, None, None).unwrap();
    *screen.core.default_layout = layout.clone();
    screen.core.server_cwd = if cwd.is_some() { "/" } else { "/base" }.into();
    let (_, tiled, floating) = &layout.tabs[0];
    let start = ScreenInstruction::OpenInitialTabs {
        origin: InitialTabOrigin::Startup,
        cwd: cwd.map(Path::to_owned),
        default_shell: None,
        tabs: vec![InitialTab {
            name: None,
            tiled: Some(tiled.clone()),
            floating: floating.clone(),
            completion: None,
        }],
        swap_tiled: vec![],
        swap_floating: vec![],
        focused: TabPosition::new(0),
        client_id: client,
    };
    assert!(
        process_instruction(&mut screen, &mut EventLoopState::default(), start)
            .unwrap()
            .is_continue()
    );
    // The host prefixes the working copies sent to ApplyLayout.
    if let Some(cwd) = cwd {
        layout.add_cwd_to_layout(cwd);
    }
    let (_, tiled, floating) = layout.tabs.remove(0);
    let Some(Run::Plugin(plugin)) = floating[0].run.clone() else {
        panic!("expected plugin")
    };
    screen
        .apply_layout(
            tiled,
            floating,
            vec![(TerminalId::new(1), None)],
            vec![],
            HashMap::from([(plugin, vec![crate::PluginId::new(7)])]),
            TAB,
            true,
            client,
            None,
        )
        .unwrap();
    let mut metadata = screen.session_save_layout_metadata(None);
    metadata.update_terminal_cwds(HashMap::from([(TerminalId::new(1), "/base/work".into())]));
    let saved = serialized(metadata);
    let mut restored = yinz_config::kdl::layout::from_kdl(&saved, None, None, None).unwrap();
    if let Some(cwd) = cwd {
        restored.add_cwd_to_layout(cwd);
    }
    for panes in [&restored.tabs[0].2, &restored.new_tab().1] {
        let Some(Run::Plugin(plugin)) = &panes[0].run else {
            panic!("{saved}")
        };
        assert_eq!(
            plugin.get_initial_cwd(),
            Some("/base/work/files".into()),
            "{saved}"
        );
    }
}
