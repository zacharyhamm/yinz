//! Manifest host dispatch, discovery and hooks.

#[cfg(test)]
const CLIENT_1: yinz_types::internal_ids::ClientId = yinz_types::internal_ids::ClientId::new(1);
#[cfg(test)]
const TERMINAL_7: yinz_types::internal_ids::TerminalId =
    yinz_types::internal_ids::TerminalId::new(7);

use super::*;
use crate::HookFiring;
use crate::PluginId;
use yinz_bus::pty::ClientTabIndexOrPaneId;
use yinz_types::data::HookPayload;
use yinz_types::input::command::TerminalAction;
use yinz_types::input::hooks::HookPoint;
use yinz_types::internal_ids::TabId;

/// Collect nonempty frames sent to the screen.
pub(super) fn rendered_output(instructions: &[ScreenInstruction]) -> Vec<String> {
    instructions
        .iter()
        .filter_map(|instruction| match instruction {
            ScreenInstruction::PluginBytes(plugin_render_assets) => Some(plugin_render_assets),
            _ => None,
        })
        .flatten()
        .map(|asset| String::from_utf8_lossy(&asset.bytes).to_string())
        .filter(|rendered| !rendered.is_empty())
        .collect()
}

fn probe_plugin(
    dir: &std::path::Path,
    grant: &str,
    configuration: BTreeMap<String, String>,
) -> RunPluginOrAlias {
    script_run_plugin_at(&probe(dir, grant).display().to_string(), configuration)
}

fn script_run_plugin_at(path: &str, configuration: BTreeMap<String, String>) -> RunPluginOrAlias {
    RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(PathBuf::from(path)),
        configuration: PluginUserConfiguration::new(configuration),
        ..Default::default()
    })
}

#[test]
#[serial(plugin_tests)]
pub fn script_plugin_loads_and_renders() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let client_id = ClientId::new(1);
    let size = Size {
        cols: 121,
        rows: 20,
    };
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("script_test_plugin".to_owned()),
        run_plugin_or_alias: probe_plugin(temp_folder.path(), "", BTreeMap::new()),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(
        teardown,
        received_screen_instructions.wait("the plugin is ready", |instructions| {
            rendered_output(instructions)
                .iter()
                .any(|frame| frame.contains("presses 0"))
                .then_some(())
        })
    );
    // The fixture subscribes to Key, so this reaches `update` and asks for a re-render.
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('a'))),
    )]));
    observed!(
        teardown,
        received_screen_instructions.wait("the key reached update", |instructions| {
            rendered_output(instructions)
                .iter()
                .any(|frame| frame.contains("presses 1"))
                .then_some(())
        })
    );
    teardown.finish();

    let rendered = rendered_output(&received_screen_instructions.lock());
    assert!(
        rendered.iter().any(|r| r.contains("hello from SDK")),
        "expected the plugin's render output, got: {:?}",
        rendered
    );
    assert!(
        rendered.iter().any(|r| r.contains("presses 1")),
        "expected the key event to have reached `update`, got: {:?}",
        rendered
    );
    assert!(
        rendered.iter().any(|r| r.contains("121")),
        "expected the pane size to reach `render`, got: {:?}",
        rendered
    );
}

/// A plugin named rather than pathed is found in the user's plugin folder.
///
/// This is what makes `plugin location="file:declared/plugin.kdl"` in a layout - and the same URL from a
/// plugin asking for a reload - mean the obvious thing without anyone spelling out an absolute
/// path. The resolution chain itself is unit-tested in `yinz-config`; what this covers is that
/// the folder actually reaches the loader through the whole plugin thread.
#[test]
#[serial(plugin_tests)]
pub fn a_script_plugin_is_found_in_the_user_plugin_dir_by_name() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let user_plugin_dir = tempdir().unwrap();
    yinz_test_support::stage_sdk_peer(user_plugin_dir.path(), "declared", "pane");

    let (plugin_thread_sender, screen_receiver, teardown) = owned_with_user_plugin_dir(
        Some(plugin_host_folder),
        None,
        Some(PathBuf::from(user_plugin_dir.path())),
    );
    let client_id = ClientId::new(1);
    let size = Size { cols: 80, rows: 10 };
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    // A bare file name, with nothing to say where it lives.
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("script_test_plugin".to_owned()),
        run_plugin_or_alias: script_run_plugin_at("declared/plugin.kdl", BTreeMap::new()),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(
        teardown,
        received_screen_instructions.render("RECIPIENT PANE")
    );
    teardown.finish();

    let rendered = rendered_output(&received_screen_instructions.lock());
    assert!(
        rendered.iter().any(|r| r.contains("RECIPIENT PANE")),
        "expected the plugin from the user plugin dir to render, got: {:?}",
        rendered
    );
}

/// A reload naming the file in full finds the plugin that was started by bare name.
///
/// The two spellings do not look alike to the plugin map: `file:declared/plugin.kdl` keeps the cwd-joined
/// path as its `location` - that is its identity, and what a dumped layout has to say - while its
/// source is read from the user's plugin folder. A reload can only name the file it wrote, so
/// without `resolved_source_path` the lookup misses, the reload is answered with
/// `PluginDoesNotExist`, and the plugin is *started again* in a second pane instead. That is what
/// this covers: the same instance re-renders, and no `AddPlugin` is sent.
#[test]
#[serial(plugin_tests)]
pub fn a_reload_by_absolute_path_reloads_a_plugin_started_by_name() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let user_plugin_dir = tempdir().unwrap();
    let plugin_file = yinz_test_support::stage_sdk_peer(user_plugin_dir.path(), "declared", "pane")
        .join("plugin.kdl");
    let source = |version: &str| {
        format!("runner \"exec\"\ncommand \"./peer\" \"declared\" \"{version}\"\npane\n")
    };
    std::fs::write(&plugin_file, source("first version")).unwrap();

    let (plugin_thread_sender, screen_receiver, teardown) = owned_with_user_plugin_dir(
        Some(plugin_host_folder),
        None,
        Some(PathBuf::from(user_plugin_dir.path())),
    );
    let client_id = ClientId::new(1);
    let size = Size { cols: 80, rows: 10 };
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    // A bare file name, exactly as a layout or a keybinding would say it.
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("script_test_plugin".to_owned()),
        run_plugin_or_alias: script_run_plugin_at("declared/plugin.kdl", BTreeMap::new()),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));

    // The reload has to arrive after the load has finished, or `plugin_is_currently_being_loaded`
    // defers it - a different path, and not the one under test.
    observed!(
        teardown,
        received_screen_instructions.wait_deadline(
            teardown
                .deadline
                .min(std::time::Instant::now() + std::time::Duration::from_secs(10)),
            |instructions| {
                rendered_output(instructions)
                    .iter()
                    .any(|rendered| rendered.contains("first version"))
                    .then_some(())
            },
            |log| format!("missing first version: {}", describe_renders(log))
        )
    );

    std::fs::write(&plugin_file, source("second version")).unwrap();
    let _ = plugin_thread_sender.send(PluginInstruction::Reload(
        Some(false),
        Some("script_test_plugin".to_owned()),
        // The absolute path, which is all a plugin that just wrote the file can name.
        script_run_plugin_at(&plugin_file.display().to_string(), BTreeMap::new()),
        TabId::new(2), // A different client's destination must not move the existing instance.
        size,
        None,
    ));

    observed!(
        teardown,
        received_screen_instructions.render("second version")
    );
    teardown.finish();

    let logged = received_screen_instructions.lock();
    let rendered = rendered_output(&logged);
    assert!(
        rendered.iter().any(|r| r.contains("second version")),
        "the reload should have re-read the file, got: {:?}",
        rendered
    );
    // One `AddPlugin`, from the initial load that opened the pane. A second one is the failure
    // this covers: the reload was answered with `PluginDoesNotExist` and started a new instance.
    let panes_opened = logged
        .iter()
        .filter(|i| matches!(i, ScreenInstruction::AddPlugin(..)))
        .count();
    assert_eq!(
        panes_opened, 1,
        "the running plugin should have been reloaded, not started a second time in a new pane"
    );
}

#[test]
#[serial(plugin_tests)]
fn a_missing_plugin_starts_in_the_requested_reload_tab() {
    let temp_folder = tempdir().unwrap();
    let (sender, screen_receiver, teardown) =
        owned_default(Some(temp_folder.path().to_owned()), None);
    let received = teardown.screen_log(screen_receiver);
    sender.send(PluginInstruction::AddClient(CLIENT_1)).unwrap();
    sender
        .send(PluginInstruction::AddClient(ClientId::new(2)))
        .unwrap();
    let destination = TabId::new(7);
    sender
        .send(PluginInstruction::Reload(
            Some(false),
            Some("new from reload".into()),
            probe_plugin(temp_folder.path(), "", BTreeMap::new()),
            destination,
            Size { cols: 80, rows: 24 },
            None,
        ))
        .unwrap();
    let tab = observed!(
        teardown,
        received.wait("missing plugin's destination", |instructions| {
            instructions
                .iter()
                .find_map(|instruction| match instruction {
                    ScreenInstruction::AddPlugin(request) => request.tab_id,
                    _ => None,
                })
        })
    );
    teardown.finish();
    assert_eq!(tab, destination);
}

#[test]
#[serial(plugin_tests)]
pub fn script_plugin_receives_its_configuration() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let client_id = ClientId::new(1);
    let size = Size { cols: 80, rows: 10 };
    let mut configuration = BTreeMap::new();
    // The fixture defaults this to "hello"; the prelude merges the user's value over the top.
    configuration.insert("greeting".to_owned(), "configured".to_owned());

    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("script_test_plugin".to_owned()),
        run_plugin_or_alias: probe_plugin(temp_folder.path(), "", configuration),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(teardown, received_screen_instructions.render("presses 0"));
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('a'))),
    )]));
    observed!(teardown, received_screen_instructions.render("presses 1"));
    teardown.finish();

    let rendered = rendered_output(&received_screen_instructions.lock());
    assert!(
        rendered.iter().any(|r| r.contains("configured from SDK")),
        "expected the merged configuration to reach `load`, got: {:?}",
        rendered
    );
}

#[test]
#[serial(plugin_tests)]
pub fn script_plugin_is_not_sent_events_it_did_not_subscribe_to() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let client_id = ClientId::new(1);
    let size = Size { cols: 80, rows: 10 };
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("script_test_plugin".to_owned()),
        run_plugin_or_alias: probe_plugin(temp_folder.path(), "", BTreeMap::new()),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(
        teardown,
        received_screen_instructions.wait("the plugin is ready", |instructions| {
            rendered_output(instructions)
                .iter()
                .any(|frame| frame.contains("presses 0"))
                .then_some(())
        })
    );
    // The fixture subscribes to Key and TabUpdate but not Timer, so this must not increment the
    // press counter or produce a render of its own.
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Timer(yinz_types::units::FractionalSeconds::new(1.0)),
    )]));
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('a'))),
    )]));
    observed!(
        teardown,
        received_screen_instructions.wait("the key reached update", |instructions| {
            rendered_output(instructions)
                .iter()
                .any(|frame| frame.contains("presses 1"))
                .then_some(())
        })
    );
    teardown.finish();

    let rendered = rendered_output(&received_screen_instructions.lock());
    assert!(
        rendered.iter().any(|r| r.contains("presses 1")),
        "the subscribed key event should have been delivered, got: {:?}",
        rendered
    );
    assert!(
        !rendered.iter().any(|r| r.contains("presses 2")),
        "the unsubscribed timer event should not have been delivered, got: {:?}",
        rendered
    );
}

/// What `yinz.agent.spawn` hands the pty thread: the planned argv - `claude`, the prompt last,
/// `--settings <hooks>` first unless hooks are off - the folder the plugin named, and the agent
/// marker whose value `agent_from_run` turns into the pane's `Spawned` record.
fn spawned_agent_command(key: char) -> yinz_types::input::command::RunCommand {
    use yinz_types::input::command::RunCommand;
    use yinz_types::internal_ids::TerminalId;
    const TERMINAL: TerminalId = TerminalId::new(42);
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, pty_receiver, screen_receiver, teardown) =
        owned_pty(Some(plugin_host_folder.clone()), None, None);
    let client_id = ClientId::new(1);
    let size = Size { cols: 80, rows: 10 };

    let received_pty_instructions = teardown.pty_with(
        pty_receiver,
        |instruction| {
            if let PtyInstruction::SpawnTerminal(_, _, _, _, _, Some(completion), _) = instruction {
                let gate = completion.launch.as_ref().unwrap();
                gate.allocated(TERMINAL);
                gate.admit(yinz_types::agent::launch::LaunchSlot {
                    pane_id: PaneId::Terminal(TERMINAL),
                    process_generation: 1,
                    tab_id: TabId::new(1),
                    tab_incarnation: "script-test".into(),
                    controller: None,
                    worker_region: None,
                    placement_generation: 1,
                });
                completion.set_affected_pane_id(PaneId::Terminal(TERMINAL));
                completion.complete_pane_placement(TabId::new(1));
            }
        },
        |_| {},
    );
    let life = teardown.owner.life.clone();
    let received_screen_instructions = teardown.screen_with(screen_receiver, move |instruction| {
        if let ScreenInstruction::ReleaseAgentLaunch { terminal_id, reply } = instruction {
            assert_eq!(*terminal_id, TERMINAL);
            // The PTY admitted a reservation, but this screen owns no layout
            // and the fixture never started a process to clean up.
            reply.send(false).expect("launch is waiting for release");
            life.mark("agent release answered");
        }
    });

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("script_spawn_plugin".to_owned()),
        run_plugin_or_alias: probe_plugin(temp_folder.path(), "RunCommands", BTreeMap::new()),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(teardown, received_screen_instructions.render("presses 0"));
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char(key))),
    )]));
    observed!(
        teardown,
        received_pty_instructions.seen("agent reservation", 1, |e| matches!(
            e,
            PtyInstruction::StartAgentReservation {
                terminal_id: TERMINAL,
                ..
            }
        ))
    );
    observed!(
        teardown,
        received_screen_instructions.seen("agent release", 1, |e| matches!(
            e,
            ScreenInstruction::ReleaseAgentLaunch {
                terminal_id: TERMINAL,
                ..
            }
        ))
    );
    observed!(
        teardown,
        received_pty_instructions.seen("revoked reservation close", 1, |e| matches!(
            e,
            PtyInstruction::ClosePane(PaneId::Terminal(TERMINAL), None)
        ))
    );
    let witness = teardown.witness();
    teardown.finish();
    // ClosePane alone also follows a timed-out release request.
    let report = witness.snapshot();
    assert!(report.marked(report.id("screen"), "agent release answered"));

    let instructions = received_pty_instructions.lock();
    let (_reservation, placement): (RunCommand, ClientTabIndexOrPaneId) = instructions
        .iter()
        .find_map(|instruction| match instruction {
            PtyInstruction::SpawnTerminal(
                Some(TerminalAction::RunCommand(run)),
                _,
                _,
                _,
                placement,
                ..,
            ) => Some((run.clone(), *placement)),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "expected `yinz.agent.spawn` to reach the pty thread, got: {:?}",
                instructions
            )
        });
    let run = instructions
        .iter()
        .find_map(|instruction| match instruction {
            PtyInstruction::StartAgentReservation { command, .. } => Some(command.clone()),
            _ => None,
        })
        .expect("the admitted reservation receives its prepared command");
    // Beside the plugin, or - when it has none, having been loaded before any client attached -
    // wherever this client is looking. Anchoring to the pane alone would have the screen forget
    // the pane and close the agent the pty thread had already started.
    assert!(
        matches!(
            placement,
            ClientTabIndexOrPaneId::PaneIdOrClient(PaneId::Plugin(_), CLIENT_1)
        ),
        "the agent pane is placed near the plugin with a client fallback, got: {placement:?}"
    );
    // The folder's name rather than its path: a `tempdir()` lives under `/tmp`, which the host
    // reads as the plugin's shared `/tmp` mount and re-translates on the way to the pty.
    assert_eq!(
        run.cwd.as_deref().and_then(|cwd| cwd.file_name()),
        temp_folder.path().file_name(),
        "`cwd = \"/host\"` is the plugin's folder: {run:?}"
    );
    run
}

#[test]
#[serial(plugin_tests)]
pub fn a_script_plugin_spawns_an_agent_pane_with_the_planned_argv_and_an_agent_marker() {
    use yinz_types::data::AGENT_PANE_CONTEXT;
    let run = spawned_agent_command('s');
    assert_eq!(run.command, PathBuf::from("env"));
    assert_eq!(
        run.args,
        [
            "YINZ_CLAUDE_INLINE_HOOKS=0",
            "yinz",
            "agent",
            "claude",
            "--command",
            "claude",
            "--",
            "fix it"
        ]
    );
    let context = run
        .originating_plugin
        .as_ref()
        .map(|origin| origin.context.clone())
        .unwrap_or_default();
    assert_eq!(
        context.get(AGENT_PANE_CONTEXT).map(String::as_str),
        Some("claude"),
        "the marker carries the kind: {context:?}"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn a_spawned_agent_is_handed_its_hooks_inline_unless_told_not_to() {
    let run = spawned_agent_command('h');
    assert_eq!(run.command, PathBuf::from("env"));
    assert_eq!(
        &run.args[..8],
        [
            "YINZ_CLAUDE_INLINE_HOOKS=1",
            "yinz",
            "agent",
            "claude",
            "--command",
            "claude",
            "--",
            "--settings"
        ]
    );
    assert!(
        run.args[8].contains("agent-report"),
        "the inline settings wire the hooks: {:?}",
        run.args
    );
    assert_eq!(run.args.last().map(String::as_str), Some("fix it"));
}

#[test]
#[serial(plugin_tests)]
pub fn script_plugin_host_command_reaches_the_pty_thread() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, pty_receiver, screen_receiver, mut teardown) =
        owned_pty(Some(plugin_host_folder), None, None);
    let client_id = ClientId::new(1);
    let size = Size { cols: 80, rows: 10 };

    let received_pty_instructions = teardown.pty_log(pty_receiver);
    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("script_test_plugin".to_owned()),
        run_plugin_or_alias: probe_plugin(
            temp_folder.path(),
            "OpenTerminalsOrPlugins",
            BTreeMap::new(),
        ),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(teardown, received_screen_instructions.render("presses 0"));
    // 't' is what the fixture maps to `yinz.open_terminal`.
    teardown.watch_launch(Cmd::OpenTerminal);
    let checkpoint = received_pty_instructions.lock().len();
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('t'))),
    )]));
    observed!(
        teardown,
        received_pty_instructions.seen_since(checkpoint, "SpawnTerminal", 1, |e| matches!(
            e,
            PtyInstruction::SpawnTerminal(..)
        ))
    );
    observed!(teardown, teardown.key_reply(Cmd::OpenTerminal, client_id));
    teardown.finish();

    let spawned = received_pty_instructions
        .lock()
        .iter()
        .any(|instruction| matches!(instruction, PtyInstruction::SpawnTerminal(..)));
    assert!(
        spawned,
        "expected `yinz.open_terminal` to reach the pty thread, got: {:?}",
        received_pty_instructions.lock()
    );
}

#[test]
#[serial(plugin_tests)]
pub fn plugin_configuration_reaches_load_without_being_re_normalized() {
    // `PluginUserConfiguration::new` strips reserved keys such as `payload`, which is right when
    // parsing a layout and wrong afterwards: a configuration that already exists must be handed
    // to the plugin as-is. Rebuilding one on the way to `load` silently dropped these keys.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let client_id = ClientId::new(1);
    let size = Size { cols: 80, rows: 10 };

    let mut configuration = PluginUserConfiguration::new(BTreeMap::new());
    // Inserted after construction, exactly as the reserved-word filter intends to allow.
    configuration.insert("payload", "carried");
    let run_plugin = RunPluginOrAlias::RunPlugin(RunPlugin {
        _allow_exec_host_cmd: false,
        location: RunPluginLocation::File(probe(temp_folder.path(), "")),
        configuration,
        ..Default::default()
    });

    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("script_test_plugin".to_owned()),
        run_plugin_or_alias: run_plugin,
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(
        teardown,
        received_screen_instructions.render("payload carried")
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Char('a'))),
    )]));
    observed!(teardown, received_screen_instructions.render("presses 1"));
    teardown.finish();

    let rendered = rendered_output(&received_screen_instructions.lock());
    assert!(
        rendered.iter().any(|r| r.contains("payload carried")),
        "the reserved-word key should have survived to `load`, got: {:?}",
        rendered
    );
}

fn agent_exit_hook(directory: &std::path::Path) -> RunPlugin {
    let source = yinz_test_support::stage_sdk_peer(
        directory,
        "reentry",
        "pane\npermissions \"ChangeApplicationState\"",
    );
    RunPlugin {
        location: RunPluginLocation::File(source),
        ..Default::default()
    }
}

fn agent_exit_hooks(hook: RunPlugin) -> yinz_types::input::hooks::Hooks {
    yinz_types::input::hooks::Hooks::from_data(BTreeMap::from([(
        HookPoint::AgentExit,
        RunPluginOrAlias::RunPlugin(hook),
    )]))
}

fn agent_exit_payload() -> BTreeMap<String, String> {
    // Restart/close fallback; local Git transitions use a real-repository harness.
    BTreeMap::from([
        ("agent_target".to_owned(), "ssh".to_owned()),
        ("agent_pane_id".to_owned(), "7".to_owned()),
        (
            "agent_pane_title".to_owned(),
            "build-box topic: Review".to_owned(),
        ),
        ("agent_cwd".to_owned(), "/work/.worktrees/topic".to_owned()),
        ("agent_exit_code".to_owned(), "0".to_owned()),
        ("agent_command".to_owned(), "codex".to_owned()),
    ])
}

/// The `AddPlugin` a hook produces, as (plugin id, pane it replaces).
///
/// Asserted on rather than counted: a hook that opens *something* is not the contract - the
/// contract is that it opens over the pane that exited, which is what makes the terminal pane
/// go behind it instead of staying on screen with its exit code.
fn hook_panes_opened(instructions: &[ScreenInstruction]) -> Vec<(PluginId, PaneId)> {
    instructions
        .iter()
        .filter_map(|instruction| match instruction {
            ScreenInstruction::AddPlugin(request) if request.should_be_in_place => request
                .pane_id_to_replace
                .map(|pane_id_to_replace| (request.plugin_id, pane_id_to_replace)),
            _ => None,
        })
        .collect()
}

#[test]
#[serial(plugin_tests)]
pub fn the_agent_exit_hook_opens_a_pane_in_place_of_the_one_that_exited() {
    // The whole of what a hook promises: the pane that exited is replaced by the plugin bound
    // to the point. Driven through `RunHook`, the way the screen fires it - the tests around
    // this one load the plugin directly, which is the half that was already covered.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let hooks = agent_exit_hooks(agent_exit_hook(temp_folder.path()));
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_with_hooks(Some(plugin_host_folder), None, None, hooks);
    let client_id = ClientId::new(1);

    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::RunHook {
        point: HookPoint::AgentExit,
        pane_id: Some(PaneId::Terminal(crate::TerminalId::new(7))),
        payload: HookFiring::ReplacePane(agent_exit_payload()),
        client_id,
    });
    observed!(
        teardown,
        received_screen_instructions.seen("AddPlugin", 1, |e| matches!(
            e,
            ScreenInstruction::AddPlugin(..)
        ))
    );
    teardown.finish();

    let opened = hook_panes_opened(&received_screen_instructions.lock());
    // The id in the title is the hook pane's own, not the terminal suppressed behind it, so it
    // is read off the same instruction rather than written out.
    let instructions = received_screen_instructions.lock();
    let (title, plugin_id) = instructions
        .iter()
        .find_map(|instruction| match instruction {
            ScreenInstruction::AddPlugin(request) => request
                .pane_title
                .as_ref()
                .map(|title| (title, request.plugin_id)),
            _ => None,
        })
        .expect("the hook opens a pane with a title");
    assert_eq!(
        title,
        &format!("[plugin_{plugin_id}] build-box topic: Review")
    );
    let reference = title.strip_prefix('[').unwrap().split_once(']').unwrap().0;
    let pane_id = reference.parse::<PaneId>().unwrap();
    assert_eq!(pane_id, PaneId::Plugin(plugin_id));
    assert_ne!(pane_id, plugin_id.to_string().parse::<PaneId>().unwrap());
    drop(instructions);
    assert_eq!(
        opened.iter().map(|(_, pane)| *pane).collect::<Vec<_>>(),
        vec![PaneId::Terminal(crate::TerminalId::new(7))],
        "expected the hook to open over pane 7, got: {:?}",
        received_screen_instructions.lock()
    );
}

#[test]
#[serial(plugin_tests)]
fn agent_exit_reentry_delivers_changed_and_identical_payloads_to_both_clients() {
    agent_exit_reentry(true, false, false);
}

#[test]
#[serial(plugin_tests)]
fn agent_exit_reentry_queues_firings_for_both_clients_during_loading() {
    agent_exit_reentry(false, false, false);
}

#[test]
#[serial(plugin_tests)]
fn agent_exit_reentry_reaches_remaining_client_after_origin_disconnects() {
    agent_exit_reentry(true, true, false);
}

#[test]
#[serial(plugin_tests)]
fn agent_exit_reentry_delivers_once_to_a_shared_instance() {
    agent_exit_reentry(true, false, true);
}

#[test]
#[serial(plugin_tests)]
fn agent_exit_reentry_queues_firings_once_for_a_shared_instance_during_loading() {
    agent_exit_reentry(false, false, true);
}

#[test]
#[serial(plugin_tests)]
fn agent_exit_reentry_reaches_a_shared_instance_after_origin_disconnects() {
    agent_exit_reentry(true, true, true);
}

fn agent_exit_reentry(wait_for_load: bool, disconnect_origin: bool, shared: bool) {
    let root = tempdir().unwrap();
    let source = yinz_test_support::stage_sdk_peer(root.path(), "reentry", "pane");
    let mut hook =
        yinz_runtime::plugin_location::run_plugin_from_url(&format!("file:{}", source.display()))
            .unwrap();
    if shared {
        hook = hook.with_configuration(BTreeMap::from([("shared".into(), "true".into())]));
    }
    let hook = RunPluginOrAlias::RunPlugin(hook);
    let (sender, receiver, teardown) = owned_with_hooks(
        Some(root.path().into()),
        None,
        None,
        yinz_types::input::hooks::Hooks::from_data(BTreeMap::from([(HookPoint::AgentExit, hook)])),
    );
    let instructions = teardown.screen_log(receiver);
    let client_id = ClientId::new(1);
    sender
        .send(PluginInstruction::AddClient(client_id))
        .unwrap();
    let other_client = ClientId::new(2);
    if !disconnect_origin {
        sender
            .send(PluginInstruction::AddClient(other_client))
            .unwrap();
    }
    let wait_for_clients = |clients: &[ClientId], text: &str| {
        instructions.wait(text, |log| {
            let assets = rendered_assets(log);
            clients
                .iter()
                .all(|expected| {
                    assets
                        .iter()
                        .any(|(client, frame)| client == expected && frame.contains(text))
                })
                .then_some(())
        })
    };
    let fire = |code: &str| {
        let mut payload = agent_exit_payload();
        payload.insert("agent_exit_code".into(), code.into());
        sender
            .send(PluginInstruction::RunHook {
                point: HookPoint::AgentExit,
                pane_id: Some(PaneId::Terminal(TERMINAL_7)),
                payload: HookFiring::ReplacePane(payload),
                client_id,
            })
            .unwrap();
    };
    fire("0");
    if !wait_for_load {
        fire("0");
    }
    let plugin_id = observed!(
        teardown,
        instructions.wait("the hook pane", |instructions| {
            hook_panes_opened(instructions).first().map(|(id, _)| *id)
        })
    );
    // The real screen sizes the new pane; the host-only harness must do that too.
    sender
        .send(PluginInstruction::Resize(plugin_id, 80, 24))
        .unwrap();
    if wait_for_load {
        observed!(teardown, instructions.render("loaded"));
        if disconnect_origin {
            sender
                .send(PluginInstruction::AddClient(other_client))
                .unwrap();
            if !shared {
                // Shared plugins reuse the loaded instance without rendering on attachment.
                observed!(teardown, wait_for_clients(&[other_client], "loaded"));
            }
            sender
                .send(PluginInstruction::RemoveClient(client_id))
                .unwrap();
        } else {
            observed!(
                teardown,
                wait_for_clients(&[client_id, other_client], "loaded")
            );
        }
        fire("0");
    }
    let recipients = if disconnect_origin {
        vec![other_client]
    } else {
        vec![client_id, other_client]
    };
    observed!(
        teardown,
        wait_for_clients(&recipients, "agent_exit:1:0:payload-ok")
    );
    fire("17");
    observed!(
        teardown,
        wait_for_clients(&recipients, "agent_exit:2:17:payload-ok")
    );
    fire("17");
    observed!(
        teardown,
        wait_for_clients(&recipients, "agent_exit:3:17:payload-ok")
    );
    teardown.finish();
    let instructions = instructions.lock();
    let opened = hook_panes_opened(&instructions);
    assert_eq!(opened.len(), 1, "{instructions:?}");
    assert_eq!(opened[0].1, PaneId::Terminal(TERMINAL_7));
    let rendered_ids: std::collections::HashSet<_> = instructions
        .iter()
        .filter_map(|instruction| match instruction {
            ScreenInstruction::PluginBytes(assets) => {
                Some(assets.iter().map(|asset| asset.plugin_id))
            },
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(rendered_ids, std::collections::HashSet::from([opened[0].0]));
}

#[test]
#[serial(plugin_tests)]
pub fn the_agent_exit_hook_opens_again_after_the_first_one_is_closed() {
    // The hook's own flow: it offers to restart the agent, and a restarted agent exits again -
    // with the same pane, cwd, command and exit code, so with the same payload and therefore
    // the same plugin identity as the hook that has just closed.
    //
    // Worth pinning because plugin identity is (location, configuration) and the hook's
    // configuration *is* its payload: the second firing looks identical to the first, and
    // anything that dedupes on that identity would answer it with the instance that has just
    // gone. The pipe in the middle is a plugin lookup landing between the two, which is the
    // shape agent produces continuously - it must not change the answer.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let hook = agent_exit_hook(temp_folder.path());
    let url = yinz_runtime::plugin_location::location_url(&hook.location).to_string();
    let hooks = agent_exit_hooks(hook);
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_with_hooks(Some(plugin_host_folder), None, None, hooks);
    let client_id = ClientId::new(1);

    let received_screen_instructions = teardown.screen_log(screen_receiver);

    let fire = || {
        let _ = plugin_thread_sender.send(PluginInstruction::RunHook {
            point: HookPoint::AgentExit,
            pane_id: Some(PaneId::Terminal(crate::TerminalId::new(7))),
            payload: HookFiring::ReplacePane(agent_exit_payload()),
            client_id,
        });
    };

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    fire();
    // Waited for rather than slept past: the id of the first hook pane is what has to be
    // unloaded, and it is not known until the screen has been told about it.
    let first = observed!(
        teardown,
        received_screen_instructions.wait("the first hook pane", |instructions| {
            hook_panes_opened(instructions).first().map(|(id, _)| *id)
        })
    );
    // A lookup of the same plugin while the first hook is still up, between the two firings.
    let _ = plugin_thread_sender.send(PluginInstruction::CliPipe {
        focus_plugin: false,
        is_eof: false,
        pipe_id: "cache-warmer".to_owned(),
        name: "ping".to_owned(),
        payload: None,
        // The same location and configuration as the hook, so this finds its instance.
        plugin: Some(url),
        args: None,
        configuration: Some(agent_exit_payload()),
        floating: Some(false),
        pane_id_to_replace: None,
        pane_title: None,
        cwd: None,
        skip_cache: false,
        cli_client_id: client_id,
        target_client_id: client_id,
        source_pane_id: None,
    });
    let _ = plugin_thread_sender.send(PluginInstruction::Unload(first));
    fire();
    observed!(
        teardown,
        received_screen_instructions.seen("AddPlugin", 2, |e| matches!(
            e,
            ScreenInstruction::AddPlugin(..)
        ))
    );
    teardown.finish();

    let opened = hook_panes_opened(&received_screen_instructions.lock());
    assert_eq!(
        opened.iter().map(|(_, pane)| *pane).collect::<Vec<_>>(),
        vec![
            PaneId::Terminal(crate::TerminalId::new(7)),
            PaneId::Terminal(crate::TerminalId::new(7))
        ],
        "expected a second hook pane over pane 7, got: {:?}",
        received_screen_instructions.lock()
    );
    assert_ne!(
        opened[0].0, opened[1].0,
        "the second hook is a new instance, not the closed one named again"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn the_agent_exit_hook_closes_the_pane_on_escape() {
    // Escape closes the pane the hook stands in for, and only then itself: closing the suppressed
    // pane first is what stops it being restored when this one goes.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, pty_receiver, screen_receiver, teardown) =
        owned_pty(Some(plugin_host_folder), None, None);
    let client_id = ClientId::new(1);
    let size = Size { cols: 80, rows: 10 };

    let received_pty_instructions = teardown.pty_log(pty_receiver);
    let received_screen_instructions = teardown.screen_log(screen_receiver);
    let hook = agent_exit_hook(temp_folder.path()).with_configuration(agent_exit_payload());

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("agent_exit_hook".to_owned()),
        run_plugin_or_alias: RunPluginOrAlias::RunPlugin(hook),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size,
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(
        teardown,
        // Drawn only once the hook may close the pane.
        received_screen_instructions.render("loaded")
    );
    let _ = plugin_thread_sender.send(PluginInstruction::Update(vec![(
        None,
        Some(client_id),
        Event::Key(KeyWithModifier::new(BareKey::Esc)),
    )]));
    // The close goes to the screen, and the hook closes itself only after it.
    observed!(
        teardown,
        received_screen_instructions.wait("ClosePane of pane 7, then CloseSelf", |events| {
            let closed = events.iter().position(|i| {
                matches!(
                    i,
                    ScreenInstruction::ClosePane(PaneId::Terminal(TERMINAL_7), ..)
                )
            })?;
            events[closed..]
                .iter()
                .any(|i| matches!(i, ScreenInstruction::CloseSelf(..)))
                .then_some(())
        })
    );
    teardown.finish();

    // The screen closes the terminal; a second close from here would bypass it.
    let pty_instructions = received_pty_instructions.lock();
    assert!(
        !pty_instructions
            .iter()
            .any(|i| matches!(i, PtyInstruction::ClosePane(..))),
        "expected no direct pty close, got: {pty_instructions:?}"
    );
}

/// Every tab rename the hook asked for, as the name it gave.
fn tab_names_set(instructions: &[ScreenInstruction]) -> Vec<String> {
    instructions
        .iter()
        .filter_map(|instruction| match instruction {
            ScreenInstruction::RenameTab {
                tab: TabTarget::Id(_),
                name,
                completion: _,
            } => Some(String::from_utf8_lossy(name).to_string()),
            _ => None,
        })
        .collect()
}

/// The `AddPlugin`s that opened nothing on screen, as plugin ids: a headless hook's loads.
fn suppressed_plugins_loaded(instructions: &[ScreenInstruction]) -> Vec<PluginId> {
    instructions
        .iter()
        .filter_map(|instruction| match instruction {
            ScreenInstruction::AddPlugin(request) if request.start_suppressed => {
                Some(request.plugin_id)
            },
            _ => None,
        })
        .collect()
}

fn headless_hook_plugin(user_plugin_dir: &std::path::Path) -> RunPluginOrAlias {
    let path = yinz_test_support::stage_sdk_peer(
        user_plugin_dir,
        "hook-pane",
        "pane\npermissions \"ChangeApplicationState\"",
    );
    script_run_plugin_at(path.to_str().unwrap(), BTreeMap::new())
}

pub(super) fn bind_hook(
    plugin_thread_sender: &SenderWithContext<PluginInstruction>,
    point: HookPoint,
    plugin: RunPluginOrAlias,
) {
    let _ = plugin_thread_sender.send(PluginInstruction::Reconfigure {
        plugin_aliases: Default::default(),
        client_id: crate::ClientId::new(1),
        keybinds: None,
        default_mode: None,
        default_shell: None,
        layout_dir: None,
        user_plugin_dir: None,
        site_plugin_dir: None,
        hooks: yinz_types::input::hooks::Hooks::from_data(BTreeMap::from([(point, plugin)])),
        context_menu: Default::default(),
        was_written_to_disk: false,
    });
}

pub(super) fn pane_exit_payload(pane_id: u32) -> HookFiring {
    HookFiring::Headless(HookPayload::PaneExit {
        pane_id: crate::TerminalId::new(pane_id),
        exit_code: Some(0),
        cwd: None,
        command: None,
        held: true,
    })
}

#[test]
#[serial(plugin_tests)]
pub fn a_headless_hook_is_loaded_on_first_fire_and_receives_the_event() {
    check_headless_hook(pane_exit_payload(7), "pane_exit:7");
}

/// The hook would never hear of a command that exited in such a folder, and its plugin would fail.
#[cfg(unix)]
#[test]
#[serial(plugin_tests)]
pub fn a_headless_hook_receives_a_cwd_that_is_not_utf8_in_its_readable_form() {
    use std::os::unix::ffi::OsStringExt;
    let mut firing = pane_exit_payload(7);
    let HookFiring::Headless(HookPayload::PaneExit { cwd, .. }) = &mut firing else {
        unreachable!()
    };
    *cwd = Some(std::ffi::OsString::from_vec(b"/work/caf\xe9".to_vec()).into());
    check_headless_hook(firing, "pane_exit:7 in /work/caf\u{fffd}");
}

fn check_headless_hook(payload: HookFiring, reported: &str) {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let user_plugin_dir = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let client_id = ClientId::new(1);

    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

    bind_hook(
        &plugin_thread_sender,
        HookPoint::PaneExit,
        headless_hook_plugin(user_plugin_dir.path()),
    );
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::RunHook {
        point: HookPoint::PaneExit,
        pane_id: Some(PaneId::Terminal(crate::TerminalId::new(7))),
        payload,
        client_id,
    });
    observed!(
        teardown,
        received_screen_instructions.seen("RenameTab", 1, |e| matches!(
            e,
            ScreenInstruction::RenameTab { .. }
        ))
    );
    teardown.finish();

    let instructions = received_screen_instructions.lock();
    assert_eq!(
        tab_names_set(&instructions),
        vec![reported.to_owned()],
        "got: {instructions:?}"
    );
    assert_eq!(
        suppressed_plugins_loaded(&instructions).len(),
        1,
        "the hook is loaded headless, once, got: {instructions:?}"
    );
    assert!(
        hook_panes_opened(&instructions).is_empty(),
        "a headless hook opens nothing in place of the pane, got: {instructions:?}"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn a_second_firing_reuses_the_headless_hook_instance() {
    // The opposite of the pane-replacing shape: the instance is found by its configured
    // identity, so a different payload is the same plugin hearing again.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let user_plugin_dir = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let client_id = ClientId::new(1);

    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );

    bind_hook(
        &plugin_thread_sender,
        HookPoint::PaneExit,
        headless_hook_plugin(user_plugin_dir.path()),
    );
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::RunHook {
        point: HookPoint::PaneExit,
        pane_id: Some(PaneId::Terminal(crate::TerminalId::new(7))),
        payload: pane_exit_payload(7),
        client_id,
    });
    // Once the first firing has been answered the plugin is up and granted; the second one
    // must reach the same instance rather than load another.
    observed!(
        teardown,
        received_screen_instructions.wait("the first firing to be named", |instructions| {
            (!tab_names_set(instructions).is_empty()).then_some(())
        })
    );
    let _ = plugin_thread_sender.send(PluginInstruction::RunHook {
        point: HookPoint::PaneExit,
        pane_id: Some(PaneId::Terminal(crate::TerminalId::new(8))),
        payload: pane_exit_payload(8),
        client_id,
    });
    observed!(
        teardown,
        received_screen_instructions.seen("RenameTab", 2, |e| matches!(
            e,
            ScreenInstruction::RenameTab { .. }
        ))
    );
    teardown.finish();

    let instructions = received_screen_instructions.lock();
    assert_eq!(
        tab_names_set(&instructions),
        vec!["pane_exit:7".to_owned(), "pane_exit:8".to_owned()],
        "got: {instructions:?}"
    );
    assert_eq!(
        suppressed_plugins_loaded(&instructions).len(),
        1,
        "one instance for every firing, got: {instructions:?}"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn a_replace_pane_hook_without_a_pane_opens_nothing() {
    // `agent_exit` replaces a pane; fired with none there is nothing to replace, and it must not
    // open its plugin somewhere else instead.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let screen_log = teardown.screen_log(screen_receiver);
    let client_id = ClientId::new(1);

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::RunHook {
        point: HookPoint::AgentExit,
        pane_id: None,
        payload: HookFiring::ReplacePane(agent_exit_payload()),
        client_id,
    });
    // The thread drains its instructions in order and `teardown` joins it, so everything it
    // was ever going to send the screen has been sent.
    teardown.finish();

    let instructions = screen_log.lock();
    assert!(
        !instructions
            .iter()
            .any(|i| matches!(i, ScreenInstruction::AddPlugin(..))),
        "got: {instructions:?}"
    );
}

#[test]
#[serial(plugin_tests)]
pub fn session_start_fires_for_the_initiating_client() {
    // Bound from the start, as a config binding is: the point fires when the first client is
    // added, which in a real session is before any reconfigure could land.
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let user_plugin_dir = tempdir().unwrap();
    let hooks = yinz_types::input::hooks::Hooks::from_data(BTreeMap::from([(
        HookPoint::SessionStart,
        headless_hook_plugin(user_plugin_dir.path()),
    )]));
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_with_hooks(Some(plugin_host_folder), None, None, hooks);
    let client_id = ClientId::new(1);
    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));

    let received_screen_instructions = teardown.grant(
        screen_receiver,
        cache_path,
        &plugin_thread_sender,
        PermissionType::ChangeApplicationState,
    );
    observed!(
        teardown,
        received_screen_instructions.seen("RenameTab", 1, |e| matches!(
            e,
            ScreenInstruction::RenameTab { .. }
        ))
    );
    teardown.finish();

    // The hook reports the payload's session name, which the plugin thread's handle supplies,
    // The SDK context and event must both carry the session name.
    let instructions = received_screen_instructions.lock();
    assert_eq!(
        tab_names_set(&instructions),
        vec!["session_start:yinz-test@yinz-test".to_owned()],
        "the harness names its session yinz-test, got: {instructions:?}"
    );
}

/// Two firings within one load's time reach one instance, in order. Before the fix the second
/// firing found no instance in the plugin map - the first was still loading - and loaded
/// another, so a hook's firings were split across two plugins and neither saw them all.
///
/// Another plugin is loaded first because the lookup that decides this reads a cached copy of
/// the plugin map, warmed on first use: with nothing loaded the copy stays empty, every lookup
/// takes the map's lock instead, and the loader - which holds that lock for the whole load -
/// makes the second firing wait until the instance is there. A session has its bar plugins,
/// so the copy is warm and stale, and the second firing sees nothing.
#[test]
#[serial(plugin_tests)]
pub fn a_firing_during_the_headless_hooks_load_reaches_the_loading_instance() {
    let temp_folder = tempdir().unwrap();
    let plugin_host_folder = PathBuf::from(temp_folder.path());
    let cache_path = plugin_host_folder.join("permissions_test.kdl");
    let user_plugin_dir = tempdir().unwrap();
    let (plugin_thread_sender, screen_receiver, teardown) =
        owned_default(Some(plugin_host_folder), None);
    let client_id = ClientId::new(1);

    // Answer each prompt by request ID, including the second plugin.
    let received_screen_instructions =
        teardown.answers(screen_receiver, cache_path, &plugin_thread_sender, |_| {
            PermissionStatus::Granted
        });

    let _ = plugin_thread_sender.send(PluginInstruction::AddClient(client_id));
    let _ = plugin_thread_sender.send(PluginInstruction::Load(Box::new(LoadPluginRequest {
        should_float: Some(false),
        should_be_open_in_place: false,
        close_replaced_pane: false,
        pane_title: Some("some_other_plugin".to_owned()),
        run_plugin_or_alias: probe_plugin(temp_folder.path(), "", BTreeMap::new()),
        tab_id: Some(TabId::new(1)),
        pane_id_to_replace: None,
        client_id,
        size: Size {
            cols: 121,
            rows: 20,
        },
        cwd: None,
        focused_plugin_id: None,
        skip_cache: false,
        should_focus_plugin: None,
        floating_pane_coordinates: None,
        completion_tx: None,
        overlay_placement: None,
    })));
    observed!(
        teardown,
        received_screen_instructions.wait(
            "the other plugin to be in the plugin map",
            |instructions| {
                instructions
                    .iter()
                    .any(|instruction| matches!(instruction, ScreenInstruction::AddPlugin(..)))
                    .then_some(())
            },
        )
    );

    bind_hook(
        &plugin_thread_sender,
        HookPoint::PaneExit,
        headless_hook_plugin(user_plugin_dir.path()),
    );
    // Back to back: the second is read off the queue while the first's load is in flight.
    for pane_id in [7, 8] {
        let _ = plugin_thread_sender.send(PluginInstruction::RunHook {
            point: HookPoint::PaneExit,
            pane_id: Some(PaneId::Terminal(crate::TerminalId::new(pane_id))),
            payload: pane_exit_payload(pane_id),
            client_id,
        });
    }
    observed!(
        teardown,
        received_screen_instructions.seen("hook rename", 2, |e| matches!(
            e,
            ScreenInstruction::RenameTab {
                tab: TabTarget::Id(_),
                ..
            }
        ))
    );
    teardown.finish();

    let instructions = received_screen_instructions.lock();
    assert_eq!(
        tab_names_set(&instructions),
        vec!["pane_exit:7".to_owned(), "pane_exit:8".to_owned()],
        "both firings, in order, got: {instructions:?}"
    );
    assert_eq!(
        suppressed_plugins_loaded(&instructions).len(),
        1,
        "one instance serves both firings, got: {instructions:?}"
    );
}

#[test]
#[serial(plugin_tests)]
fn migration_initializes_notification_policy_without_repeating_session_start() {
    let directory = tempdir().unwrap();
    let mut bindings = BTreeMap::new();
    for (point, mode) in [
        (HookPoint::SessionStart, "watch"),
        (HookPoint::Notification, "declared"),
    ] {
        let path =
            yinz_test_support::stage_sdk_peer(directory.path(), mode, "pane").join("plugin.kdl");
        bindings.insert(
            point,
            RunPluginOrAlias::RunPlugin(
                yinz_runtime::plugin_location::run_plugin_from_url(&format!(
                    "file:{}",
                    path.display()
                ))
                .unwrap(),
            ),
        );
    }
    let operation = "migration-bootstrap".to_owned();
    let (sender, server, screen, mut teardown) = owned_services(
        Some(directory.path().to_owned()),
        None,
        None,
        yinz_types::input::hooks::Hooks::from_data(bindings),
        None,
        None,
        None,
        Some(operation.clone()),
    );
    teardown.migration = Some(channels::bounded(0));
    teardown.server_log(server);
    let screen_log = teardown.screen_log(screen);
    sender
        .send(PluginInstruction::AddClient(ClientId::new(1)))
        .unwrap();
    sender
        .send(PluginInstruction::AddClient(ClientId::new(2)))
        .unwrap();
    let (reply, receive) = std::sync::mpsc::channel();
    sender
        .send(PluginInstruction::ResumeAfterUpdate { operation, reply })
        .unwrap();
    observed!(
        teardown,
        receive
            .recv_timeout(
                teardown
                    .deadline
                    .saturating_duration_since(std::time::Instant::now())
            )
            .map_err(|e| format!("migration response: {e}"))
    )
    .unwrap();
    teardown.finish();
    let instructions = screen_log.lock();
    let policies: Vec<_> = instructions
        .iter()
        .filter_map(|instruction| match instruction {
            ScreenInstruction::NotificationPolicy(Some(id), None) => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(
        policies.len(),
        1,
        "notification policy must initialize once"
    );
    assert_eq!(
        suppressed_plugins_loaded(&instructions),
        policies,
        "only the notification policy should load; startup must not replay after resume"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[serial(plugin_tests)]
fn manifest_location_notification_uses_incoming_directory() {
    let root = tempdir().unwrap();
    let tools = root.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    std::fs::write(tools.join("launch"), "").unwrap();
    std::fs::write(
        tools.join("plugin.kdl"),
        "runner \"absent\"\nentrypoint \"launch\"\nworkers \"job\"\n",
    )
    .unwrap();
    let (sender, screen, teardown) = owned_default(None, None);
    let log = teardown.screen_log(screen);
    sender.send(PluginInstruction::AddClient(CLIENT_1)).unwrap();
    let config =
        yinz_config::config::Config::from_kdl(r#"hooks { notification "file:tools"; }"#, None)
            .unwrap();
    sender
        .send(PluginInstruction::Reconfigure {
            plugin_aliases: config.plugins,
            client_id: CLIENT_1,
            keybinds: None,
            default_mode: None,
            default_shell: None,
            layout_dir: None,
            user_plugin_dir: Some(root.path().into()),
            site_plugin_dir: None,
            hooks: config.hooks,
            context_menu: Default::default(),
            was_written_to_disk: false,
        })
        .unwrap();
    let id = observed!(
        teardown,
        log.wait("notification policy selection", |events| {
            events.iter().find_map(|event| match event {
                ScreenInstruction::NotificationPolicy(id, reason)
                    if id.is_some() || reason.is_some() =>
                {
                    Some(*id)
                },
                _ => None,
            })
        })
    )
    .expect("policy should resolve in the incoming user directory");
    observed!(teardown, log.wait("manifest policy failure", |events| {
        events.iter().any(|event| matches!(event, ScreenInstruction::NotificationPolicyUnavailable { plugin_id, .. } if *plugin_id == id)).then_some(())
    }));
    let (reply, receive) = std::sync::mpsc::channel();
    sender
        .send(PluginInstruction::PluginRequest {
            request: yinz_types::cli::PluginRequest {
                operation: yinz_types::cli::PluginOperation::List,
                target: None,
                configuration: None,
                fallback: None,
                candidates: vec![],
                caller: None,
            },
            client_id: CLIENT_1,
            reply,
        })
        .unwrap();
    let list = receive.recv_timeout(default_timeout()).unwrap().unwrap();
    teardown.finish();
    let policy = list.plugins.iter().find(|plugin| plugin.id == id).unwrap();
    let error = policy.latest_error.as_deref().unwrap();
    assert!(
        error.contains("unknown plugin runner \"absent\""),
        "{error}"
    );
    assert!(
        error.contains(tools.canonicalize().unwrap().to_str().unwrap()),
        "{error}"
    );
}
