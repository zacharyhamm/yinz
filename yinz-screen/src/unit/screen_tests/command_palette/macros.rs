//! What the palette and the macro runner do with a macro, one step at a time.

use super::*;
use std::collections::BTreeMap;
use yinz_bus::macros::MacroRun;
use yinz_config::macros::commands::{PaletteCommand, COMMANDS};

type Instructions = Receiver<(ScreenInstruction, ErrorContext)>;

fn macro_screen(macros: &str) -> (Screen, Instructions) {
    let mut screen = screen();
    let config = Config::from_kdl(&format!("macros {{\n{macros}\n}}"), None).unwrap();
    screen.core.macros = config.macros;
    let receiver = palette_actions_receiver(&mut screen);
    (screen, receiver)
}

fn run(screen: &mut Screen, name: &str, args: &[(&str, &str)]) {
    let args = args
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    screen.run_macro(CLIENT, name.into(), args, None);
}

type Answer = tokio::sync::oneshot::Receiver<yinz_bus::route::ActionCompletionResult>;

/// Runs a macro as a command does that waits for its end.
fn run_and_wait(screen: &mut Screen, name: &str) -> Answer {
    let (sender, answer) = tokio::sync::oneshot::channel();
    let completion = yinz_bus::route::NotificationEnd::new(sender);
    screen.run_macro(CLIENT, name.into(), BTreeMap::new(), Some(completion));
    answer
}

/// The macro as it waits for its next turn on the screen thread.
fn queued(receiver: &Instructions) -> Option<MacroRun> {
    receiver
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            ScreenInstruction::ContinueMacro(run) => Some(*run),
            _ => None,
        })
}

fn notifications(receiver: &Instructions) -> Vec<String> {
    receiver
        .try_iter()
        .filter_map(|(instruction, _)| match instruction {
            ScreenInstruction::Notify(message, ..) => Some(message),
            _ => None,
        })
        .collect()
}

fn frame(screen: &mut Screen) -> String {
    let receiver = screen_wired_to_server(screen);
    let mut grid = grid_for_render_snapshot(SIZE);
    render_frame_into(screen, &receiver, CLIENT, &mut grid)
}

#[test]
fn every_command_is_a_palette_row_or_says_why_not() {
    let (mut screen, _receiver) = macro_screen(r#""Any" { detach; }"#);
    screen.toggle_command_palette(CLIENT);
    let state = screen.palette.palettes().get(&CLIENT).unwrap();
    for spec in COMMANDS {
        let id = match spec.id {
            "duplicate-agent" => "agent:duplicate",
            "fork-agent" => "agent:fork",
            // These name rows that depend on the installed agents and plugins.
            "spawn-agent" | "plugin-action" => continue,
            id => id,
        };
        assert!(state.has_action(id), "{id}");
    }
}

#[test]
fn a_macro_row_runs_the_macro_and_closes_the_palette() {
    let (mut screen, receiver) =
        macro_screen(r#""Tidy up" { description "Close all"; aliases "broom"; close-pane; }"#);
    palette_search(&mut screen, "broom");
    let text = frame(&mut screen);
    assert!(
        text.contains("› Tidy up") && text.contains("Close all"),
        "{text}"
    );
    palette_key(&mut screen, BareKey::Enter);
    assert!(!screen.palette.has_open_palettes());
    let run = queued(&receiver).unwrap();
    assert_eq!((run.name.as_str(), run.steps.len()), ("Tidy up", 1));
    assert!(run.announce);
}

#[test]
fn a_macro_row_shows_the_key_that_runs_it() {
    let (mut screen, _receiver) = macro_screen(r#""Tidy up" { close-pane; }"#);
    screen.core.mode_info.entry(CLIENT).or_default().keybinds = vec![(
        InputMode::Normal,
        vec![(
            KeyWithModifier::new(BareKey::F(7)),
            vec![Action::RunMacro {
                name: "Tidy up".into(),
                args: BTreeMap::new(),
            }],
        )],
    )];
    palette_search(&mut screen, "Tidy up");
    let text = frame(&mut screen);
    assert!(text.contains("F7"), "{text}");
}

#[test]
fn the_form_of_a_macro_keeps_wrong_values_until_they_are_right() {
    let (mut screen, receiver) =
        macro_screen(r#""Rename" { arg "name" label="New name"; rename-pane "{name}"; }"#);
    palette_search(&mut screen, "Rename");
    // The macro and the palette's own rows share the word.
    screen
        .palette
        .state_mut(CLIENT)
        .widget_mut()
        .select_id("macro:Rename");
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    let text = frame(&mut screen);
    assert!(text.contains("New name needs a value"), "{text}");
    assert!(queued(&receiver).is_none());
    palette_key(&mut screen, BareKey::Up);
    screen.command_palette_handles_input(&None, b"logs", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    assert!(!screen.palette.has_open_palettes());
    assert_eq!(
        queued(&receiver).unwrap().steps[0],
        yinz_config::macros::Step::Palette(PaletteCommand::RenamePane("logs".into()))
    );
}

/// A reload can change the macro while its form is open.
#[test]
fn the_values_of_a_form_go_to_the_arguments_that_it_showed() {
    let body = r#"rename-pane "{x}-{y}";"#;
    for (args, expected) in [
        (r#"arg "y"; arg "x";"#, Some("AA-BB")),
        (r#"arg "y"; arg "z" default=""; arg "x";"#, Some("AA-BB")),
        (r#"arg "x"; arg "y"; arg "z";"#, None),
    ] {
        let (mut screen, receiver) =
            macro_screen(&format!(r#""Join" {{ arg "x"; arg "y"; {body} }}"#));
        run(&mut screen, "Join", &[]);
        screen.command_palette_handles_input(&None, b"AA", false, CLIENT);
        palette_key(&mut screen, BareKey::Enter);
        screen.command_palette_handles_input(&None, b"BB", false, CLIENT);
        let reloaded = format!(r#"macros {{ "Join" {{ {args} {body} }}; }}"#);
        screen.core.macros = Config::from_kdl(&reloaded, None).unwrap().macros;
        palette_key(&mut screen, BareKey::Enter);
        palette_key(&mut screen, BareKey::Enter);
        let Some(expected) = expected else {
            let text = frame(&mut screen);
            assert!(text.contains("z needs a value"), "{text}");
            assert!(queued(&receiver).is_none());
            continue;
        };
        assert_eq!(
            queued(&receiver).unwrap().steps[0],
            yinz_config::macros::Step::Palette(PaletteCommand::RenamePane(expected.into())),
            "{args}"
        );
    }
}

#[test]
fn a_run_asks_for_the_arguments_it_lacks_and_keeps_the_others() {
    let (mut screen, receiver) = macro_screen(
        r#""Log" { arg "branch"; arg "side" { choices "right" "down"; }; split-right "git" "log" "{branch}"; }"#,
    );
    run(&mut screen, "Log", &[("branch", "topic")]);
    let text = frame(&mut screen);
    assert!(text.contains("topic") && text.contains("side:"), "{text}");
    assert!(queued(&receiver).is_none());
    screen.close_command_palette(CLIENT);

    run(&mut screen, "Log", &[("branch", "topic"), ("side", "down")]);
    assert!(!screen.palette.has_open_palettes());
    assert!(!queued(&receiver).unwrap().announce);
}

#[test]
fn a_command_waits_for_the_form_of_its_macro_and_for_the_run() {
    let macros = r#""Ask" { arg "name" default="x"; rename-pane "{name}"; }"#;
    let (mut screen, receiver) = macro_screen(macros);
    let mut answer = run_and_wait(&mut screen, "Ask");
    assert!(screen.palette.has_open_palettes());
    assert!(answer.try_recv().is_err(), "the form is still open");
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    let mut run = queued(&receiver).unwrap();
    assert!(answer.try_recv().is_err(), "no step has run");
    run.steps.clear();
    screen.continue_macro(run);
    assert_eq!(answer.try_recv().unwrap().error_message, None);

    let mut answer = run_and_wait(&mut screen, "Ask");
    screen.close_command_palette(CLIENT);
    let error = answer.try_recv().unwrap().error_message.unwrap();
    assert_eq!(error, "Macro \"Ask\" did not run: its form was closed");

    // Another run takes the palette over.
    let mut first = run_and_wait(&mut screen, "Ask");
    let mut second = run_and_wait(&mut screen, "Ask");
    assert!(first.try_recv().unwrap().error_message.is_some());
    assert!(second.try_recv().is_err());
}

/// The last step can end the session before the screen hears that it is done.
#[test]
fn a_command_learns_that_every_step_is_done_even_if_nothing_continues_the_macro() {
    for (steps, succeeds) in [("fullscreen", true), ("fullscreen; fullscreen", false)] {
        let (mut screen, receiver) = macro_screen(&format!(r#""Last" {{ {steps}; }}"#));
        let mut answer = run_and_wait(&mut screen, "Last");
        let run = queued(&receiver).unwrap();
        screen.continue_macro(run);
        loop {
            match receiver.recv_timeout(Duration::from_secs(5)).unwrap().0 {
                ScreenInstruction::ContinueMacro(run) => {
                    drop(run);
                    break;
                },
                instruction => drop(instruction),
            }
        }
        let error = answer.try_recv().unwrap().error_message;
        assert_eq!(error.is_none(), succeeds, "{steps}: {error:?}");
    }
}

#[test]
fn a_command_learns_that_its_client_left_before_the_last_step() {
    let (mut screen, receiver) = macro_screen(r#""Look" { change-theme "alpha"; close-pane; }"#);
    let _server = screen_wired_to_server(&mut screen);
    let mut answer = run_and_wait(&mut screen, "Look");
    let run = queued(&receiver).unwrap();
    screen.continue_macro(run);
    assert!(answer.try_recv().is_err(), "the theme is not set yet");
    screen.remove_client(CLIENT).unwrap();
    let error = answer.try_recv().unwrap().error_message.unwrap();
    assert_eq!(error, "Macro \"Look\" did not finish");
}

#[test]
fn a_run_that_cannot_start_says_why() {
    let (mut screen, receiver) = macro_screen(
        r#""Log" { arg "side" { choices "right" "down"; }; new-pane placement="{side}"; }"#,
    );
    for (name, args, reason) in [
        ("Gone", vec![], "there is no macro with this name"),
        ("Log", vec![("top", "1")], "There is no argument \"top\""),
        (
            "Log",
            vec![("side", "up")],
            "side must be one of right, down",
        ),
    ] {
        run(&mut screen, name, &args);
        let messages = notifications(&receiver);
        assert_eq!(messages, [format!("Macro {name:?} did not run: {reason}")]);
        assert!(!screen.palette.has_open_palettes());
    }
}

#[test]
fn a_macro_stops_at_the_step_that_fails() {
    let (mut screen, receiver) =
        macro_screen(r#""Groups" { switch-tab-group "Missing"; close-pane; }"#);
    run(&mut screen, "Groups", &[]);
    let run = queued(&receiver).unwrap();
    screen.continue_macro(run);
    let messages = notifications(&receiver);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].starts_with("Macro \"Groups\" stopped at step 1: "),
        "{messages:?}"
    );
    assert_eq!(screen.core.tabs[&TabId::new(0)].pane_infos().len(), 1);
}

#[test]
fn each_step_acts_on_the_pane_that_has_focus_then() {
    let (mut screen, receiver) = macro_screen(r#""Twice" { fullscreen; fullscreen; }"#);
    run(&mut screen, "Twice", &[]);
    let mut macro_run = queued(&receiver).unwrap();
    for pane in [1, 2] {
        let pane = PaneId::Terminal(TerminalId::new(pane));
        if pane != PaneId::Terminal(TerminalId::new(1)) {
            screen
                .get_active_tab_mut(CLIENT)
                .unwrap()
                .horizontal_split(pane, None, None, CLIENT, None, None)
                .unwrap();
        }
        screen.continue_macro(macro_run);
        match receiver.recv_timeout(Duration::from_secs(5)).unwrap().0 {
            ScreenInstruction::ToggleFullscreen {
                target, completion, ..
            } => {
                assert_eq!(target, yinz_bus::screen_target::PaneTarget::Pane(pane));
                drop(completion);
            },
            other => panic!("unexpected instruction: {other:?}"),
        }
        macro_run = match receiver.recv_timeout(Duration::from_secs(5)).unwrap().0 {
            ScreenInstruction::ContinueMacro(run) => *run,
            other => panic!("unexpected instruction: {other:?}"),
        };
        assert_eq!(macro_run.error, None);
    }
    screen.continue_macro(macro_run);
    assert!(notifications(&receiver).is_empty(), "a key needs no toast");
}

#[test]
fn a_macro_waits_for_the_theme_and_stops_if_it_does_not_change() {
    for (answer, expected) in [
        (Ok("Theme: alpha".to_owned()), None),
        (
            Err("Theme 'alpha' is no longer available".to_owned()),
            Some("Macro \"Look\" stopped at step 1: Theme 'alpha' is no longer available"),
        ),
    ] {
        let (mut screen, receiver) =
            macro_screen(r#""Look" { change-theme "alpha" save=true; agents; }"#);
        let server = screen_wired_to_server(&mut screen);
        run(&mut screen, "Look", &[]);
        let run = queued(&receiver).unwrap();
        screen.continue_macro(run);
        let request = server
            .try_iter()
            .find_map(|(instruction, _)| match instruction {
                ServerInstruction::SavePaletteTheme {
                    request,
                    name,
                    permanent,
                    ..
                } => Some((request, name, permanent)),
                _ => None,
            })
            .unwrap();
        assert_eq!((request.1.as_str(), request.2), ("alpha", true));
        assert!(!screen.palette.has_open_palettes());
        screen.palette_theme_saved(CLIENT, request.0, answer);
        assert_eq!(screen.palette.has_open_palettes(), expected.is_none());
        assert_eq!(
            notifications(&receiver).first().map(String::as_str),
            expected
        );
    }
}

#[test]
fn a_macro_opens_a_row_of_the_palette_over_whatever_it_shows() {
    let (mut screen, receiver) = macro_screen(
        r#""Name it" { rename-tab; }
        "Ghost" { spawn-agent "no-such-agent"; }"#,
    );
    palette_search(&mut screen, "something else");
    run(&mut screen, "Name it", &[]);
    let name_it = queued(&receiver).unwrap();
    screen.continue_macro(name_it);
    let text = frame(&mut screen);
    assert!(
        text.contains("Rename tab") && text.contains("Name:"),
        "{text}"
    );

    run(&mut screen, "Ghost", &[]);
    let ghost = queued(&receiver).unwrap();
    screen.continue_macro(ghost);
    assert!(!screen.palette.has_open_palettes());
    let messages = notifications(&receiver);
    assert!(
        messages[0].contains("cannot start the agent \"no-such-agent:directory\""),
        "{messages:?}"
    );
}

#[test]
fn a_palette_page_acts_on_the_pane_that_the_steps_before_it_focused() {
    let (mut screen, receiver) = macro_screen(r#""Name it" { rename-pane; }"#);
    screen.toggle_command_palette(CLIENT);
    let opened = PaneId::Terminal(TerminalId::new(2));
    screen
        .get_active_tab_mut(CLIENT)
        .unwrap()
        .horizontal_split(opened, None, None, CLIENT, None, None)
        .unwrap();
    assert_eq!(screen.get_active_pane_id(&CLIENT), Some(opened));
    run(&mut screen, "Name it", &[]);
    let name_it = queued(&receiver).unwrap();
    screen.continue_macro(name_it);
    screen.command_palette_handles_input(&None, b"logs", false, CLIENT);
    palette_key(&mut screen, BareKey::Enter);
    palette_key(&mut screen, BareKey::Enter);
    let renamed = receiver
        .try_iter()
        .find_map(|(instruction, _)| match instruction {
            ScreenInstruction::ActivateCommandPaletteAction {
                action: Action::RenamePaneByPaneId { pane_id, .. },
                ..
            } => pane_id,
            _ => None,
        });
    assert_eq!(renamed, Some(opened));
}

#[test]
fn a_macro_runs_a_plugin_action_by_its_id() {
    let mut view = SourceView::closed(screen());
    view.register("other", "1");
    let config = Config::from_kdl(
        r#"macros { "Import" { plugin-action provider="other" action="import"; }; }"#,
        None,
    )
    .unwrap();
    view.screen.core.macros = config.macros;
    let receiver = palette_actions_receiver(&mut view.screen);
    run(&mut view.screen, "Import", &[]);
    let import = queued(&receiver).unwrap();
    view.screen.continue_macro(import);
    view.discovered();
    let text = view.paint();
    assert!(
        text.contains("other · import") && text.contains("Loading…"),
        "{text}"
    );
    let number = view.reply(&["export", "import"]);
    assert_eq!(view.executed().0, format!("import#{number}"));
}

#[test]
fn a_macro_names_the_plugin_action_that_is_missing() {
    let mut view = SourceView::closed(screen());
    view.register("other", "1");
    let config = Config::from_kdl(
        r#"macros { "Import" { plugin-action provider="other" action="import"; }; }"#,
        None,
    )
    .unwrap();
    view.screen.core.macros = config.macros;
    let receiver = palette_actions_receiver(&mut view.screen);
    run(&mut view.screen, "Import", &[]);
    let import = queued(&receiver).unwrap();
    view.screen.continue_macro(import);
    view.discovered();
    view.reply(&["export"]);
    let text = view.paint();
    assert!(text.contains("other has no action import now."), "{text}");
}

/// A step before this one can have started the plugin.
#[test]
fn a_macro_waits_for_a_plugin_that_has_not_registered_its_actions() {
    let config = Config::from_kdl(
        r#"macros { "Import" { plugin-action provider="other" action="import"; }; }"#,
        None,
    )
    .unwrap();
    let open = || {
        let mut view = SourceView::closed(screen());
        view.screen.core.macros = config.macros.clone();
        let receiver = palette_actions_receiver(&mut view.screen);
        let mut answer = run_and_wait(&mut view.screen, "Import");
        let import = queued(&receiver).unwrap();
        view.screen.continue_macro(import);
        // The command learns only that the page opened.
        assert_eq!(answer.try_recv().unwrap().error_message, None);
        let text = view.paint();
        assert!(
            text.contains("other · import") && text.contains("Loading…"),
            "{text}"
        );
        view
    };

    let mut view = open();
    view.register("other", "1");
    view.discovered();
    let number = view.reply(&["export", "import"]);
    assert_eq!(view.executed().0, format!("import#{number}"));

    let mut view = open();
    let timeout = view.launch_timeout();
    assert!(view.screen.plugin_palette_instruction(timeout));
    let text = view.paint();
    assert!(
        text.contains("No plugin provides other actions. Has it started?"),
        "{text}"
    );
}

/// The configuration change that the palette asked for.
fn stored(receiver: &Receiver<(ServerInstruction, ErrorContext)>) -> String {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if let ServerInstruction::ReconfigureAllClients {
            config,
            write_config_to_disk,
            ..
        } = receiver
            .recv_timeout(left)
            .expect("a configuration change")
            .0
        {
            assert!(write_config_to_disk);
            return config;
        }
    }
}

fn submit(screen: &mut Screen, id: &str, values: &[&str]) {
    screen.handle_palette_outcome(
        CLIENT,
        crate::ui::command_palette::Outcome::Submit {
            id: id.into(),
            values: values.iter().map(|value| (*value).to_owned()).collect(),
        },
    );
}

/// The change on its way back from the server, which confirmed it.
fn answered(receiver: &Instructions) -> yinz_bus::macros::MacroEdit {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if let ScreenInstruction::MacroEditDone(edit) =
            receiver.recv_timeout(left).expect("an answer").0
        {
            assert_eq!(edit.result, Ok(true));
            return *edit;
        }
    }
}

#[test]
fn a_refused_change_keeps_the_page_and_what_was_typed() {
    let (mut screen, receiver) = macro_screen(r#""Old" { detach; }"#);
    screen.toggle_command_palette(CLIENT);
    submit(&mut screen, "delete-macro:Old", &[]);
    let server = screen_wired_to_server(&mut screen);
    submit(&mut screen, "confirm-delete-macro:Old", &[]);
    stored(&server);
    let mut edit = answered(&receiver);
    edit.result = Err("Changes refused".into());
    screen.macro_edit_done(edit);
    let text = frame(&mut screen);
    assert!(
        text.contains("Delete macro Old?") && text.contains("Changes refused"),
        "{text}"
    );
    screen.close_command_palette(CLIENT);

    palette_search(&mut screen, "Create macro");
    palette_key(&mut screen, BareKey::Enter);
    for value in ["New", "Leave", "detach"] {
        screen.command_palette_handles_input(&None, value.as_bytes(), false, CLIENT);
        palette_key(&mut screen, BareKey::Enter);
    }
    let server = screen_wired_to_server(&mut screen);
    palette_key(&mut screen, BareKey::Enter);
    stored(&server);
    let confirmed = answered(&receiver);
    let mut refused = confirmed.clone();
    refused.result = Err("Changes refused".into());
    screen.macro_edit_done(refused.clone());
    let text = frame(&mut screen);
    for shown in ["Create macro", "New", "Leave", "detach", "Changes refused"] {
        assert!(text.contains(shown), "{shown}: {text}");
    }
    assert!(notifications(&receiver).is_empty());

    // The form can be sent again as it is.
    let server = screen_wired_to_server(&mut screen);
    palette_key(&mut screen, BareKey::Enter);
    stored(&server);
    let again = answered(&receiver);
    // An answer to the first attempt leaves the page of the second alone.
    screen.macro_edit_done(refused);
    assert!(screen.palette.has_open_palettes());
    assert_eq!(
        notifications(&receiver),
        ["Save macro New: Changes refused"]
    );
    let (name, it) = again.stored.clone().unwrap();
    screen.core.macros.insert(name, it);
    screen.macro_edit_done(again);
    assert!(!screen.palette.has_open_palettes());
    assert_eq!(notifications(&receiver), ["Completed: Save macro New"]);

    // The session has the change although the file does not, so nothing is lost.
    let mut unsaved = confirmed;
    unsaved.result = Err("Changes applied to the session but not saved.".into());
    screen.macro_edit_done(unsaved);
    assert_eq!(
        notifications(&receiver),
        ["Save macro New: Changes applied to the session but not saved."]
    );
}

#[test]
fn a_change_that_a_later_file_overrides_is_not_called_completed() {
    for (id, values, expected) in [
        (
            "edit-macro:Old",
            vec!["Old", "", "close-tab"],
            "Save macro Old: another configuration file still defines \"Old\"",
        ),
        (
            "edit-macro:Old",
            vec!["New", "", "detach"],
            "Save macro New: another configuration file still defines \"Old\"",
        ),
        (
            "confirm-delete-macro:Old",
            vec![],
            "Delete macro Old: another configuration file still defines \"Old\"",
        ),
    ] {
        let (mut screen, receiver) = macro_screen(r#""Old" { detach; }"#);
        screen.toggle_command_palette(CLIENT);
        let server = screen_wired_to_server(&mut screen);
        submit(&mut screen, id, &values);
        stored(&server);
        let edit = answered(&receiver);
        if let Some((name, it)) = edit.stored.clone().filter(|(name, _)| name != "Old") {
            screen.core.macros.insert(name, it);
        }
        screen.macro_edit_done(edit);
        assert!(!screen.palette.has_open_palettes());
        assert_eq!(notifications(&receiver), [expected]);
    }
}

#[test]
fn the_palette_writes_changes_and_deletes_macros() {
    let (mut screen, receiver) = macro_screen(r#""Old" { detach; }"#);

    screen.toggle_command_palette(CLIENT);
    for (values, reason) in [
        (["", "", "detach"], "Enter a name"),
        (["Old", "", "detach"], "There is already a macro \"Old\""),
        (["New", "", ""], "Add at least one command"),
        (["New", "", "detahc"], "Did you mean \"detach\"?"),
    ] {
        submit(&mut screen, "create-macro", &values);
        let shown = frame(&mut screen);
        assert!(shown.contains(reason), "{reason}: {shown}");
    }
    let server = screen_wired_to_server(&mut screen);
    submit(&mut screen, "create-macro", &["New", "Leave", "detach"]);
    assert!(screen.palette.has_open_palettes(), "nothing is saved yet");
    let created = Config::from_kdl(&stored(&server), None).unwrap();
    assert_eq!(created.macros["New"].description, "Leave");
    // What the session reads back is the macro that the form held.
    screen.core.macros.extend(created.macros);
    screen.macro_edit_done(answered(&receiver));
    assert!(!screen.palette.has_open_palettes());
    assert_eq!(notifications(&receiver), ["Completed: Save macro New"]);

    screen.toggle_command_palette(CLIENT);
    submit(&mut screen, "edit-macro:Old", &["Renamed", "", "close-tab"]);
    let renamed = stored(&server);
    assert!(
        renamed.contains("remove") && renamed.contains("\"Old\"") && renamed.contains("Renamed"),
        "{renamed}"
    );
    screen.close_command_palette(CLIENT);

    screen.toggle_command_palette(CLIENT);
    submit(&mut screen, "delete-macro:Old", &[]);
    assert!(screen.palette.has_open_palettes(), "deleting asks first");
    let text = frame(&mut screen);
    assert!(text.contains("Delete macro Old?"), "{text}");
    let server = screen_wired_to_server(&mut screen);
    submit(&mut screen, "confirm-delete-macro:Old", &[]);
    let deleted = stored(&server);
    assert!(
        deleted.contains("remove") && deleted.contains("\"Old\""),
        "{deleted}"
    );
}
