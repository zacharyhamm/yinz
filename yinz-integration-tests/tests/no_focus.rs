#![cfg(unix)]

use std::time::Instant;
use yinz_cli::args::CliAction;
use yinz_integration_tests::{
    claim_first_terminal_and_wait_for_prompt, default_timeout, start_yinz, FakePtyHandle,
    LayoutInfo, TestRunner, TestSession, PROMPT, TERMINAL_SIZE,
};
use yinz_types::data::PaneId;
use yinz_types::input::command::TerminalAction;
use yinz_types::internal_ids::TabId;

/// The panes on the left are too short to divide, and their width is fixed. A new pane can only
/// join the stack.
const STACK_BESIDE_FIXED_PANES: &str = r#"
layout {
    default_tab_template {
        pane size=1 borderless=true {
            plugin location="tab-bar"
        }
        children
        pane size=1 borderless=true {
            plugin location="status-bar"
        }
    }
    tab {
        pane split_direction="vertical" {
            pane size=30 { pane; pane; pane; }
            pane stacked=true {
                pane command="typed-into" focus=true
                pane command="other-member"
            }
        }
    }
}
"#;

fn no_focus_new_pane_action(command: &[&str]) -> CliAction {
    CliAction::NewPane {
        direction: None,
        command: command.iter().map(|part| part.to_string()).collect(),
        remote_host: None,

        plugin: None,
        cwd: None,
        floating: false,
        in_place: false,
        close_replaced_pane: false,
        pane_id: None,
        name: None,
        close_on_exit: false,
        start_suspended: false,
        configuration: None,
        configuration_json: None,
        skip_plugin_cache: false,
        x: None,
        y: None,
        width: None,
        height: None,
        pinned: None,
        overlay: None,
        modal: None,
        stacked: false,
        blocking: false,
        block_until_exit_success: false,
        block_until_exit_failure: false,
        block_until_exit: false,
        unblock_condition: None,
        near_current_pane: false,
        no_focus: true,
        borderless: None,
        tab_id: None,
    }
}

fn no_focus_new_tab_action() -> CliAction {
    CliAction::NewTab {
        name: None,
        layout: None,
        layout_string: None,
        layout_dir: None,
        cwd: None,
        initial_command: vec![],
        initial_plugin: None,
        close_on_exit: false,
        start_suspended: false,
        block_until_exit_success: false,
        block_until_exit_failure: false,
        block_until_exit: false,
        no_focus: true,
    }
}

fn wait_until_stdin_contains(handle: &FakePtyHandle, needle: &[u8]) {
    let deadline = Instant::now() + default_timeout();
    loop {
        let bytes = handle.stdin_bytes();
        if bytes.windows(needle.len()).any(|window| window == needle) {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for pane to receive {:?}, received {:?}",
                String::from_utf8_lossy(needle),
                String::from_utf8_lossy(&bytes),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn stdin_contains(handle: &FakePtyHandle, needle: &[u8]) -> bool {
    handle
        .stdin_bytes()
        .windows(needle.len())
        .any(|window| window == needle)
}

#[test]
fn new_pane_no_focus_leaves_input_on_the_original_pane() {
    let mut yinz = start_yinz();
    let original_pane = claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.run_cli_action(no_focus_new_pane_action(&["unfocused-command"]));
    let unfocused_pane = yinz.expect_pty_spawn();
    unfocused_pane.output(PROMPT);
    yinz.wait_until(
        "second pane appeared alongside the first",
        |grid_snapshot| grid_snapshot.text.matches("$").count() >= 2,
    );

    let probe = b"nofocusprobe";
    yinz.send_stdin(probe);
    wait_until_stdin_contains(&original_pane, probe);
    assert!(
        !stdin_contains(&unfocused_pane, probe),
        "input leaked into the pane that was opened with --no-focus"
    );
    yinz.quit();
}

/// A session with `STACK_BESIDE_FIXED_PANES`, and the pane of its stack that the user types in.
fn start_in_a_stack_beside_fixed_panes(stacked_pane_list: bool) -> (TestSession, FakePtyHandle) {
    let yinz = TestRunner::new(TERMINAL_SIZE)
        .with_config(&format!("stacked_pane_list {stacked_pane_list}"))
        .with_layout(LayoutInfo::Stringified(
            STACK_BESIDE_FIXED_PANES.to_string(),
        ))
        .start();
    let panes: Vec<_> = (0..5).map(|_| yinz.expect_pty_spawn()).collect();
    let runs = |pane: &FakePtyHandle, name: &str| {
        matches!(
            pane.terminal_action(),
            Some(TerminalAction::RunCommand(run)) if run.command.ends_with(name)
        )
    };
    let typed_into = panes
        .into_iter()
        .find(|pane| runs(pane, "typed-into"))
        .expect("the layout runs the command");
    typed_into.output(b"ready to type");
    yinz.wait_until("the stack is open on the focused pane", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.contains("ready to type")
            && grid_snapshot.contains("other-member")
    });
    (yinz, typed_into)
}

#[test]
fn new_pane_no_focus_leaves_input_in_the_stack_that_takes_the_pane() {
    for (stacked_pane_list, from_the_pane) in [(true, false), (false, false), (true, true)] {
        let (mut yinz, typed_into) = start_in_a_stack_beside_fixed_panes(stacked_pane_list);

        let action = no_focus_new_pane_action(&["unfocused-command"]);
        if from_the_pane {
            yinz.run_cli_action_in_pane(action, &typed_into);
        } else {
            yinz.run_cli_action(action);
        }
        let unfocused_pane = yinz.expect_pty_spawn();
        unfocused_pane.output(b"output of the new pane");
        yinz.wait_until("the new pane is a closed member", |grid_snapshot| {
            grid_snapshot.contains("unfocused-command")
                && grid_snapshot.contains("other-member")
                && grid_snapshot.contains("ready to type")
                && !grid_snapshot.contains("output of the new pane")
        });

        let probe = b"nofocusprobe";
        yinz.send_stdin(probe);
        wait_until_stdin_contains(&typed_into, probe);
        assert!(
            !stdin_contains(&unfocused_pane, probe),
            "input leaked into the pane that was opened with --no-focus"
        );
        yinz.quit();
    }
}

/// `--tab-id` and `--near-current-pane` say where the pane goes, not that the user stays where
/// they are. In the stack in use, the pane opens and takes the input.
#[test]
fn new_pane_in_a_tab_or_near_a_pane_opens_the_stack_that_takes_it() {
    for (stacked_pane_list, near_the_pane) in [(true, false), (false, false), (true, true)] {
        let (mut yinz, typed_into) = start_in_a_stack_beside_fixed_panes(stacked_pane_list);

        let mut action = no_focus_new_pane_action(&["shown-command"]);
        if let CliAction::NewPane {
            no_focus,
            near_current_pane,
            tab_id,
            ..
        } = &mut action
        {
            *no_focus = false;
            *near_current_pane = near_the_pane;
            *tab_id = (!near_the_pane).then_some(TabId::new(0));
        }
        yinz.run_cli_action_in_pane(action, &typed_into);
        let shown_pane = yinz.expect_pty_spawn();
        shown_pane.output(b"output of the new pane");
        yinz.wait_until("the stack is open on the new pane", |grid_snapshot| {
            grid_snapshot.contains("output of the new pane")
                && !grid_snapshot.contains("ready to type")
        });

        let probe = b"shownprobe";
        yinz.send_stdin(probe);
        wait_until_stdin_contains(&shown_pane, probe);
        assert!(
            !stdin_contains(&typed_into, probe),
            "input went to the pane that the new one covers"
        );
        yinz.quit();
    }
}

/// The user types in a floating pane while something else embeds it by its ID. The rest of the
/// line goes to the same program.
#[test]
fn embedding_the_focused_floating_pane_by_id_keeps_the_input_in_it() {
    for stacked_pane_list in [true, false] {
        let (mut yinz, typed_into) = start_in_a_stack_beside_fixed_panes(stacked_pane_list);
        let mut action = no_focus_new_pane_action(&["floating-command"]);
        if let CliAction::NewPane {
            no_focus, floating, ..
        } = &mut action
        {
            *no_focus = false;
            *floating = true;
        }
        yinz.run_cli_action(action);
        let floating_pane = yinz.expect_pty_spawn();
        floating_pane.output(b"floating output");
        yinz.wait_until("the floating pane is open", |grid_snapshot| {
            grid_snapshot.contains("floating output")
        });
        yinz.send_stdin(b"first-part");
        wait_until_stdin_contains(&floating_pane, b"first-part");

        yinz.run_cli_action(CliAction::TogglePaneEmbedOrFloating {
            pane_id: Some(PaneId::Terminal(floating_pane.terminal_id()).to_string()),
        });
        yinz.wait_until("the stack is open on the embedded pane", |grid_snapshot| {
            grid_snapshot.contains("floating output") && !grid_snapshot.contains("ready to type")
        });
        yinz.send_stdin(b"second-part");
        wait_until_stdin_contains(&floating_pane, b"second-part");
        assert!(!stdin_contains(&typed_into, b"second-part"));
        yinz.quit();
    }
}

#[test]
fn new_pane_without_no_focus_moves_input_to_the_new_pane() {
    let mut yinz = start_yinz();
    let original_pane = claim_first_terminal_and_wait_for_prompt(&yinz);

    let mut focusing_action = no_focus_new_pane_action(&["focused-command"]);
    if let CliAction::NewPane { no_focus, .. } = &mut focusing_action {
        *no_focus = false;
    }
    yinz.run_cli_action(focusing_action);
    let focused_pane = yinz.expect_pty_spawn();
    focused_pane.output(PROMPT);
    yinz.wait_until(
        "second pane appeared alongside the first",
        |grid_snapshot| grid_snapshot.text.matches("$").count() >= 2,
    );

    let probe = b"focusprobe";
    yinz.send_stdin(probe);
    wait_until_stdin_contains(&focused_pane, probe);
    assert!(
        !stdin_contains(&original_pane, probe),
        "input reached the original pane even though the new pane should have taken focus"
    );
    yinz.quit();
}

#[test]
fn new_tab_no_focus_leaves_focus_on_the_original_tab() {
    let mut yinz = start_yinz();
    let original_pane = claim_first_terminal_and_wait_for_prompt(&yinz);

    yinz.run_cli_action(no_focus_new_tab_action());
    let new_tab_pane = yinz.expect_pty_spawn();
    new_tab_pane.output(PROMPT);
    yinz.wait_until("a second tab exists in the tab bar", |grid_snapshot| {
        grid_snapshot.text.contains("Tab #2")
    });

    let probe = b"nofocusprobe";
    yinz.send_stdin(probe);
    wait_until_stdin_contains(&original_pane, probe);
    assert!(
        !stdin_contains(&new_tab_pane, probe),
        "input leaked into the tab that was created with --no-focus"
    );
    yinz.quit();
}
