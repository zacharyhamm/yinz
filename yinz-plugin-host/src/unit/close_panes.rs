//! Closing panes from a plugin: the screen gets one close per pane, and nothing goes to the pty
//! or plugin thread directly. The screen asks those to free what it closes.

use super::pane_control::{close_multiple_panes, close_plugin_pane, close_terminal_pane};
use crate::plugin_map::PluginEnv;
use crate::{PaneId, PluginInstruction};
use std::thread;
use yinz_bus::pty::PtyInstruction;
use yinz_bus::screen::ScreenInstruction;
use yinz_runtime::channels::{self, ChannelWithContext, SenderWithContext};
use yinz_types::data::Event;
use yinz_types::internal_ids::{PluginId, TerminalId};

const TERMINAL: PaneId = PaneId::Terminal(TerminalId::new(7));
const PLUGIN: PaneId = PaneId::Plugin(PluginId::new(8));

/// The event routing publishes to plugins for every action, whatever it does.
fn is_input_received(instruction: &PluginInstruction) -> bool {
    matches!(
        instruction,
        PluginInstruction::Update(events)
            if events.iter().all(|(_, _, event)| matches!(event, Event::InputReceived))
    )
}

/// Run `close` and assert that it sent the screen exactly one close for each of `expected`, in
/// order, and asked nothing of the pty and plugin threads.
fn assert_closes_through_the_screen(close: impl FnOnce(&PluginEnv), expected: &[PaneId]) {
    assert_screen_decides(close, expected, None);
}

/// The same, with the screen refusing each close with `refusal`, as it does for a guarded pane.
fn assert_screen_decides(
    close: impl FnOnce(&PluginEnv),
    expected: &[PaneId],
    refusal: Option<&'static str>,
) {
    let mut env = crate::test_env::test_env();
    let (to_screen, screen): ChannelWithContext<ScreenInstruction> = channels::unbounded();
    let (to_pty, pty): ChannelWithContext<PtyInstruction> = channels::unbounded();
    let (to_plugin, plugin): ChannelWithContext<PluginInstruction> = channels::unbounded();
    env.senders.to_screen = Some(SenderWithContext::new(to_screen));
    env.senders.to_pty = Some(SenderWithContext::new(to_pty));
    env.senders.to_plugin = Some(SenderWithContext::new(to_plugin));
    // Each close waits for its completion, which the screen answers by dropping it.
    let host = thread::spawn(move || {
        screen
            .iter()
            .map(|(instruction, _)| match instruction {
                ScreenInstruction::ClosePane(pane, None, Some(mut completion), None) => {
                    if let Some(refusal) = refusal {
                        completion.set_exit_status(1);
                        completion.set_error_message(refusal.into());
                    }
                    pane
                },
                other => panic!("expected a routed close, got {other:?}"),
            })
            .collect::<Vec<_>>()
    });

    close(&env);

    let to_pty: Vec<_> = pty.try_iter().map(|(instruction, _)| instruction).collect();
    assert!(to_pty.is_empty(), "sent to the pty thread: {to_pty:?}");
    let to_plugin: Vec<_> = plugin
        .try_iter()
        .map(|(instruction, _)| instruction)
        .filter(|instruction| !is_input_received(instruction))
        .collect();
    assert!(
        to_plugin.is_empty(),
        "sent to the plugin thread: {to_plugin:?}"
    );
    // The last screen sender goes with the environment, which ends the host thread.
    drop(env);
    assert_eq!(host.join().unwrap(), expected);
}

#[test]
fn close_terminal_pane_sends_one_screen_close() {
    assert_closes_through_the_screen(
        |env| close_terminal_pane(env, TerminalId::new(7)),
        &[TERMINAL],
    );
}

#[test]
fn close_plugin_pane_sends_one_screen_close() {
    assert_closes_through_the_screen(|env| close_plugin_pane(env, PluginId::new(8)), &[PLUGIN]);
}

#[test]
fn close_multiple_panes_sends_one_screen_close_per_pane() {
    let panes = [
        PLUGIN,
        TERMINAL,
        PaneId::Terminal(TerminalId::new(9)),
        PaneId::Plugin(PluginId::new(10)),
    ];
    assert_closes_through_the_screen(|env| close_multiple_panes(env, panes.to_vec()), &panes);
}

#[test]
fn a_close_refused_by_a_close_guard_frees_nothing() {
    let refusal = Some("Agent is still working (plugin_7)");
    assert_screen_decides(
        |env| close_terminal_pane(env, TerminalId::new(7)),
        &[TERMINAL],
        refusal,
    );
    assert_screen_decides(
        |env| close_multiple_panes(env, vec![TERMINAL, PLUGIN]),
        &[TERMINAL, PLUGIN],
        refusal,
    );
}
