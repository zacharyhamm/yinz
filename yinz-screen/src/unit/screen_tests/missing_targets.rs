//! `yinz action` says so when the tab or pane it names is not there.
use super::paneless_plugins::{answer, completion, Harness, CLIENT};
use super::*;
use crate::screen::thread_main::{process_instruction, EventLoopState};
use yinz_bus::route::{ActionCompletionResult, NotificationEnd};

/// The client an action from a CLI connection acts for when nobody is attached.
const CLI: ClientId = ClientId::new(10);

/// Commands that name a tab or a pane, with `TAB`, `NUMBER`, `NAME` and `PANE` for it.
const COMMANDS: &[&str] = &[
    "go-to-tab NUMBER",
    "go-to-tab-by-id TAB",
    "go-to-tab-name NAME",
    "rename-tab-by-id TAB other",
    "rename-tab --tab-id TAB other",
    "undo-rename-tab --tab-id TAB",
    "move-tab right --tab-id TAB",
    "toggle-active-sync-tab --tab-id TAB",
    "next-swap-layout --tab-id TAB",
    "previous-swap-layout --tab-id TAB",
    "write 97 --pane-id PANE",
    "write-chars a --pane-id PANE",
    "paste a --pane-id PANE",
    "send-keys a --pane-id PANE",
    "resize increase --pane-id PANE",
    "focus-pane-id PANE",
    "move-pane right --pane-id PANE",
    "move-pane-backwards --pane-id PANE",
    "clear --pane-id PANE",
    "scroll-up --pane-id PANE",
    "scroll-down --pane-id PANE",
    "scroll-to-top --pane-id PANE",
    "scroll-to-bottom --pane-id PANE",
    "page-scroll-up --pane-id PANE",
    "page-scroll-down --pane-id PANE",
    "half-page-scroll-up --pane-id PANE",
    "half-page-scroll-down --pane-id PANE",
    "toggle-fullscreen --pane-id PANE",
    "toggle-no-ui-fullscreen --pane-id PANE",
    "rename-pane other --pane-id PANE",
    "undo-rename-pane --pane-id PANE",
    "set-pane-color --pane-id PANE --reset",
    "toggle-pane-borderless --pane-id PANE",
    "set-pane-borderless --pane-id PANE",
    "toggle-pane-pinned --pane-id PANE",
    "toggle-pane-embed-or-floating --pane-id PANE",
    "change-floating-pane-coordinates --pane-id PANE --x 1",
    "stack-panes -- PANE terminal_0",
    "stack-panes -- terminal_0 PANE",
    "show-floating-panes --tab-id TAB",
    "hide-floating-panes --tab-id TAB",
    "dump-screen --pane-id PANE",
    "dump-screen --ansi --pane-id PANE",
    "dump-screen --pane-id PANE --path FILE",
    "dump-screen --ansi --pane-id PANE --path FILE",
    "close-pane --pane-id PANE",
    "close-tab --tab-id TAB",
    "close-tab-by-id TAB",
];

fn parse(command: &str) -> Vec<Action> {
    let command = command.to_owned();
    // The derived parser needs more than a test's stack.
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            let args = ["yinz", "action"].into_iter().chain(command.split(' '));
            let args = yinz_cli::args::CliArgs::try_parse_invocation(args)
                .unwrap_or_else(|error| panic!("{command}: {error}"));
            let Some(yinz_cli::args::Command::Action(action)) = args.command else {
                panic!("{command} is not an action");
            };
            let here = Box::new(|| PathBuf::from("."));
            yinz_cli::actions::actions_from_cli(
                *action,
                yinz_cli::actions::PathResolution::Local(here),
                None,
            )
            .unwrap_or_else(|error| panic!("{command}: {error}"))
        })
        .unwrap()
        .join()
        .unwrap()
}

fn run(session: &MockSession, command: &str) -> ActionCompletionResult {
    let mut last = None;
    for action in parse(command) {
        let (_, result) = route_action(
            action,
            CLI,
            Some(CLI),
            None,
            session.senders.clone(),
            None,
            None,
            None,
            false,
            ActionCaller::Cli,
        )
        .unwrap();
        last = result;
    }
    last.unwrap_or_else(|| panic!("{command} has no result"))
}

/// A session with a pane in each of two tabs and a thread that takes what is written to them.
fn session() -> (MockScreen, Vec<std::thread::JoinHandle<()>>) {
    let mut mock = MockScreen::new(Size { cols: 80, rows: 24 });
    let writer = mock.pty_writer_receiver.take().unwrap();
    let screen = mock.run(None, vec![]);
    let writer = std::thread::spawn(move || {
        while let Ok((instruction, _)) = writer.recv() {
            if matches!(instruction, PtyWriteInstruction::Exit) {
                break;
            }
        }
    });
    (mock, vec![screen, writer])
}

#[test]
fn every_command_with_a_missing_target_reports_it() {
    let (mut mock, threads) = session();
    let session = mock.clone_session_metadata();
    let mut silent = vec![];
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("dump");
    for command in COMMANDS {
        let missing = command
            .replace("PANE", "terminal_77")
            .replace("FILE", file.to_str().unwrap())
            .replace("NUMBER", "9")
            .replace("NAME", "nosuch")
            .replace("TAB", "99");
        let result = run(&session, &missing);
        let refused = result.exit_status == Some(1)
            && result
                .error_message
                .as_deref()
                .is_some_and(|error| error.contains("not found"));
        if !refused {
            silent.push((missing, result.exit_status, result.error_message));
        }
    }
    mock.teardown(threads);
    assert!(silent.is_empty(), "{silent:#?}");
}

#[test]
fn a_command_whose_target_exists_reports_no_error() {
    let (mut mock, threads) = session();
    let session = mock.clone_session_metadata();
    let mut refused = vec![];
    // These end the target, need more than one tiled pane, or answer with a status of their own.
    let left_out = [
        "close-",
        "stack-panes",
        "toggle-pane-pinned",
        "toggle-pane-embed",
        "change-floating",
        "show-floating",
        "hide-floating",
        // The text it answers with goes to the server, which holds the completion.
        "dump-screen",
    ];
    for command in COMMANDS {
        if left_out.iter().any(|prefix| command.starts_with(prefix)) {
            continue;
        }
        let present = command
            .replace("PANE", "terminal_0")
            .replace("NUMBER", "1")
            .replace("NAME", "other")
            .replace("TAB", "0");
        if command.starts_with("go-to-tab-name") {
            run(&session, "rename-tab-by-id 0 other");
        }
        let result = run(&session, &present);
        if result.error_message.is_some() || result.exit_status.is_some() {
            refused.push((present, result.exit_status, result.error_message));
        }
    }
    mock.teardown(threads);
    assert!(refused.is_empty(), "{refused:#?}");
}

fn request(
    harness: &mut Harness,
    make: impl FnOnce(Option<NotificationEnd>) -> ScreenInstruction,
) -> ActionCompletionResult {
    let (completion, rx) = completion();
    let mut state = EventLoopState::default();
    let flow = process_instruction(&mut harness.screen, &mut state, make(Some(completion)));
    assert!(flow.unwrap().is_continue());
    answer(rx)
}

fn go_to_name(harness: &mut Harness, name: &str, create: bool) -> ActionCompletionResult {
    request(harness, |completion| {
        ScreenInstruction::GoToTabName(name.into(), None, create, Some(CLI), completion)
    })
}

fn detached() -> Harness {
    let mut harness = Harness::new();
    harness.screen.remove_client(CLIENT).unwrap();
    assert!(harness.screen.core.active_tab_ids.is_empty());
    harness
}

#[test]
fn a_named_tab_is_created_while_nobody_is_attached() {
    let mut harness = detached();
    let (completion, mut rx) = completion();
    let flow = process_instruction(
        &mut harness.screen,
        &mut EventLoopState::default(),
        ScreenInstruction::GoToTabName("bar".into(), None, true, Some(CLI), Some(completion)),
    );
    assert!(flow.unwrap().is_continue());

    let created: Vec<_> = harness
        .screen
        .core
        .tabs
        .values()
        .filter(|tab| tab.name() == "bar")
        .map(|tab| tab.id())
        .collect();
    assert_eq!(created, [TabId::new(1)]);
    // The layout answers, with the new tab's id, once it lands.
    assert!(rx.try_recv().is_err());
    let asked =
        harness
            .plugin_instructions()
            .into_iter()
            .find_map(|instruction| match instruction {
                PluginInstruction::NewTab(.., tab, _, _, focus, _, completion) => {
                    Some((tab, focus, completion.is_some()))
                },
                _ => None,
            });
    assert_eq!(asked, Some((created[0], false, true)));
}

#[test]
fn creating_a_named_tab_that_exists_returns_it_while_nobody_is_attached() {
    let mut harness = detached();
    let tab = harness.screen.core.tabs.get_mut(&TabId::new(0)).unwrap();
    tab.set_name("bar".into());
    let result = go_to_name(&mut harness, "bar", true);
    assert_eq!(result.affected_tab_id, Some(TabId::new(0)));
    assert_eq!(result.error_message, None);
    assert_eq!(harness.screen.core.tabs.len(), 1);
}

#[test]
fn a_tab_that_is_still_loading_is_not_reported_missing() {
    let mut harness = Harness::new();
    let loading = TabId::new(1);
    harness
        .screen
        .new_tab(loading, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    let mut state = EventLoopState::default();
    for (number, missing) in [(2, false), (9, true)] {
        let (completion, rx) = completion();
        let flow = process_instruction(
            &mut harness.screen,
            &mut state,
            ScreenInstruction::GoToTab {
                tab: TabTarget::Number(yinz_types::internal_ids::TabNumber::new(number)),
                client: Some(CLIENT),
                completion: Some(completion),
            },
        );
        assert!(flow.unwrap().is_continue());
        assert_eq!(answer(rx).error_message.is_some(), missing, "{number}");
    }
    let deferred = &state.pending_for_test().tab_switches;
    assert_eq!(deferred.queued(), [(loading, CLIENT)]);
}

#[test]
fn closing_a_tab_by_a_position_it_does_not_have_is_refused() {
    let mut harness = Harness::new();
    let position = |position| TabTarget::Position(TabPosition::new(position));
    let refused = request(&mut harness, |completion| ScreenInstruction::CloseTab {
        tab: position(4),
        completion,
    });
    assert_eq!(refused.exit_status, Some(1));
    assert_eq!(harness.screen.core.tabs.len(), 1);
    new_tab(&mut harness.screen, 2, TabId::new(1));
    let closed = request(&mut harness, |completion| ScreenInstruction::CloseTab {
        tab: position(1),
        completion,
    });
    assert_eq!(closed.exit_status, None);
    assert_eq!(harness.screen.core.tabs.len(), 1);
}

#[test]
fn moving_a_tab_after_a_deletion_waits_for_the_last_layout_and_answers_once() {
    let first = TabId::new(7);
    let second = TabId::new(19);
    let loading = TabId::new(22);
    for (tab, direction) in [
        (TabTarget::Focused(CLIENT), Direction::Left),
        (TabTarget::Id(first), Direction::Right),
    ] {
        for close in [
            Some(TabTarget::Id(loading)),
            Some(TabTarget::Position(TabPosition::new(2))),
            None,
        ] {
            let mut harness = Harness::new();
            let screen = &mut harness.screen;
            let mut state = EventLoopState::default();
            new_tab(screen, 2, first);
            new_tab(screen, 3, second);
            screen.close_tab_by_id(TabId::new(0)).unwrap();
            screen
                .new_tab(loading, (vec![], vec![]), None, Some(CLIENT))
                .unwrap();
            assert_eq!(screen.core.active_tab_ids[&CLIENT], second);

            let (done, mut answer) = completion();
            let request = ScreenInstruction::MoveTab {
                tab,
                direction,
                completion: Some(done),
            };
            assert!(process_instruction(screen, &mut state, request)
                .unwrap()
                .is_continue());
            assert_eq!(
                screen.get_tab_id_at_position(TabPosition::new(0)),
                Some(first)
            );
            assert!(matches!(
                answer.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));

            let cancel = match close {
                Some(tab) => ScreenInstruction::CloseTab {
                    tab,
                    completion: None,
                },
                None => ScreenInstruction::LayoutSpawnFailed(loading, None),
            };
            assert!(process_instruction(screen, &mut state, cancel)
                .unwrap()
                .is_continue());
            assert!(!screen.has_pending_tabs());
            assert_eq!(
                screen.get_tab_id_at_position(TabPosition::new(0)),
                Some(second)
            );
            assert_eq!(
                screen.get_tab_id_at_position(TabPosition::new(1)),
                Some(first)
            );
            assert_eq!(answer.try_recv().unwrap().error_message, None);
        }
    }
}

/// Ask for the first tab, which has loaded, while another one is still loading.
fn navigate_to_first_tab_while_another_loads(tab: TabTarget, client: Option<ClientId>) {
    let mut harness = Harness::new();
    let screen = &mut harness.screen;
    let mut state = EventLoopState::default();
    let current = TabId::new(8);
    let loading = TabId::new(12);
    new_tab(screen, 2, current);
    screen
        .new_tab(loading, (vec![], vec![]), None, Some(CLIENT))
        .unwrap();
    let request = ScreenInstruction::GoToTab {
        tab,
        client,
        completion: None,
    };
    assert!(process_instruction(screen, &mut state, request)
        .unwrap()
        .is_continue());
    assert_eq!(screen.core.active_tab_ids[&CLIENT], current);
    let cancel = ScreenInstruction::LayoutSpawnFailed(loading, None);
    assert!(process_instruction(screen, &mut state, cancel)
        .unwrap()
        .is_continue());
    assert_eq!(screen.core.active_tab_ids[&CLIENT], TabId::new(0));
}

#[test]
fn numbered_navigation_waits_even_when_the_requested_tab_has_loaded() {
    let first = TabTarget::Number(yinz_types::internal_ids::TabNumber::new(1));
    navigate_to_first_tab_while_another_loads(first, Some(CLIENT));
}

#[test]
fn navigation_by_id_waits_even_when_the_requested_tab_has_loaded() {
    // It acts for the first attached client when it names none, or one that is not attached.
    for client in [Some(CLIENT), Some(CLI), None] {
        navigate_to_first_tab_while_another_loads(TabTarget::Id(TabId::new(0)), client);
    }
}

#[test]
fn toggling_after_navigation_by_id_returns_to_the_tab_that_was_left() {
    for (repeats, client) in [(1, Some(CLIENT)), (2, Some(CLIENT)), (1, None)] {
        let mut harness = Harness::new();
        let (left, target) = (TabId::new(8), TabId::new(0));
        new_tab(&mut harness.screen, 2, left);
        assert_eq!(harness.screen.core.active_tab_ids[&CLIENT], left);
        for _ in 0..repeats {
            request(&mut harness, |completion| ScreenInstruction::GoToTab {
                tab: TabTarget::Id(target),
                client,
                completion,
            });
            assert_eq!(harness.screen.core.active_tab_ids[&CLIENT], target);
        }
        for expected in [left, target] {
            harness.screen.toggle_tab(CLIENT).unwrap();
            assert_eq!(
                harness.screen.core.active_tab_ids[&CLIENT], expected,
                "{repeats} {client:?}"
            );
        }
    }
}
