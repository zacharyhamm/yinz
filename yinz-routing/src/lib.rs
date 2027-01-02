//! Synchronous action dispatch over the thread bus, shared by the server and plugin host.

#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

mod completion;
mod panes;
mod queries;

use completion::{send_error_to_client, send_output_to_client};
pub use completion::{wait_for_action_completion, wait_for_session_save, PLUGIN_SAVE_TIMEOUT};
use panes::new_pane_routing;
use std::collections::{BTreeMap, HashSet};
use tokio::sync::oneshot;
use yinz_bus::route::{ActionCompletionResult, NotificationEnd};

use uuid::Uuid;
use yinz_bus::thread_bus::ThreadSenders;
use yinz_bus::{
    os_input_output::ClientTransport,
    plugins::PluginInstruction,
    pty::PtyInstruction,
    screen::{
        DumpScreenRequest, LaunchOrFocusPluginRequest, LaunchPluginRequest,
        NewFloatingPluginPaneRequest, NewInPlacePluginPaneRequest, NewTabRequest,
        NewTiledPluginPaneRequest, OverrideLayoutRequest, PaneMovement, PaneTarget,
        ScreenInstruction, ScrollMotion, SwapDirection, TabTarget,
    },
    PaneId, ServerInstruction,
};
use yinz_errors::prelude::*;
use yinz_types::geometry::{Direction, ResizeStrategy};
use {
    yinz_types::data::Event, yinz_types::data::NewPanePlacement,
    yinz_types::data::SessionConnection, yinz_types::input::actions::Action,
    yinz_types::input::actions::SearchDirection, yinz_types::input::actions::SearchOption,
    yinz_types::input::command::TerminalAction,
};

use yinz_bus::ClientId;

// `route_action` must not borrow from the `session_data` read guard.
// otherwise blocking-CLI actions
// (`wait_forever=true`) park this function while still holding the guard,
// deadlocking concurrent `session_data.write()`s.
/// Whether a key's resolved actions take an open context menu with them.
///
/// A key that writes to the pane is handled in `ScreenInstruction::WriteCharacter`, which gives the
/// menu first refusal on the keys it uses and dismisses it for the rest. Anything else was resolved
/// to its own instructions here and never passes that point, so a menu would survive the tab
/// switch, focus move or layout change it is now describing wrongly.
pub fn actions_dismiss_context_menu(actions: &[Action]) -> bool {
    actions
        .iter()
        .any(|action| !matches!(action, Action::Write { .. } | Action::WriteChars { .. }))
}

/// Whether a key's resolved actions copy text, and so must not tell the plugins about the input.
///
/// The status bar shows "Text copied to..." from a `CopyToClipboard` and drops it again on the next
/// `InputReceived`, so the keystroke that *caused* the copy must not send one - the same rule the
/// mouse path keeps with `MouseEffect::leave_clipboard_message`. It has to be decided for the whole
/// batch rather than per action, because the copy is routed to completion before the rest of the
/// key's actions are: `bind "Enter" { Copy; SwitchToMode "Normal"; }` sets the message with the
/// first action and would clear it with the second.
pub fn actions_leave_clipboard_message(actions: &[Action]) -> bool {
    actions
        .iter()
        .any(|action| action.leaves_clipboard_message())
}

/// Reported when a save request is dropped before its checkpoint is written.
pub const SAVE_ENDED_EARLY: &str =
    "Session was not saved: the save ended before the checkpoint was written";

/// Who asked for an action. This decides when it counts as done and how long to wait for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionCaller {
    /// An attached client: a key, a mouse action, a menu or a palette. The client's next input
    /// waits for the action.
    Interactive,
    /// A `yinz action` command, which prints the outcome and exits.
    Cli,
    /// A plugin, which reads the result itself.
    Plugin,
    /// A step of a macro. Nothing but the next step waits for it, so it can take its time.
    Macro,
}

impl ActionCaller {
    /// The completion of input written to whichever pane is focused. Only a client's input may
    /// wait for a plugin pane to handle it, and only an interactive client's is done once queued.
    fn input_completion(self, sender: oneshot::Sender<ActionCompletionResult>) -> NotificationEnd {
        match self {
            ActionCaller::Interactive | ActionCaller::Macro => {
                NotificationEnd::new_client_input(sender)
            },
            ActionCaller::Cli => NotificationEnd::new_cli_input(sender),
            ActionCaller::Plugin => NotificationEnd::new(sender),
        }
    }
}

pub fn route_action(
    action: Action,
    client_id: ClientId,
    cli_client_id: Option<ClientId>,
    pane_id: Option<PaneId>,
    senders: ThreadSenders,
    default_shell: Option<TerminalAction>,
    seen_cli_pipes: Option<&mut HashSet<String>>,
    os_input: Option<Box<dyn ClientTransport>>,
    leaves_clipboard_message: bool,
    caller: ActionCaller,
) -> Result<(bool, Option<ActionCompletionResult>)> {
    route_action_with_key_origin(
        action,
        client_id,
        cli_client_id,
        pane_id,
        senders,
        default_shell,
        seen_cli_pipes,
        os_input,
        leaves_clipboard_message,
        caller,
        None,
    )
}

pub fn route_action_with_key_origin(
    action: Action,
    client_id: ClientId,
    cli_client_id: Option<ClientId>,
    pane_id: Option<PaneId>,
    senders: ThreadSenders,
    default_shell: Option<TerminalAction>,
    seen_cli_pipes: Option<&mut HashSet<String>>,
    os_input: Option<Box<dyn ClientTransport>>,
    leaves_clipboard_message: bool,
    caller: ActionCaller,
    key_origin: Option<ClientId>,
) -> Result<(bool, Option<ActionCompletionResult>)> {
    let refusal = if senders
        .session_update_quiesced
        .load(std::sync::atomic::Ordering::Acquire)
    {
        Some("This session is updating Yinz; retry the action after reconnecting.".to_owned())
    } else {
        yinz_bus::route::validate_action_layout(&action).err()
    };
    if let Some(reason) = refusal {
        send_error_to_client(cli_client_id, os_input.as_deref(), &reason);
        return Ok((
            false,
            Some(ActionCompletionResult {
                confirmed: true,
                switch_source_retained: false,
                agent_tab: None,
                exit_status: None,
                affected_pane_id: None,
                affected_tab_id: None,
                created_tab_id: None,
                error_message: Some(reason),
                stdout_message: None,
            }),
        ));
    }
    let err_context = || format!("failed to route action for client {client_id}");
    let action_name = action.to_string();

    if !action.is_mouse_action() && !leaves_clipboard_message {
        // mouse actions should only send InputReceived to plugins
        // if they do not result in text being marked, this is handled in Tab
        // - and a key whose actions copy text is silent for the same reason, see
        // `actions_leave_clipboard_message`
        senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                None,
                Some(client_id),
                Event::InputReceived,
            )]))
            .with_context(err_context)?;
    }

    let creates_group = matches!(
        action,
        Action::NewNamedTabGroup { .. } | Action::GoToTabGroupName { create: true, .. }
    );
    let creates_pane = matches!(
        action,
        Action::NewPane { .. }
            | Action::NewTiledPane { .. }
            | Action::NewFloatingPane { .. }
            | Action::NewInPlacePane { .. }
            | Action::NewStackedPane { .. }
            | Action::EditFile { .. }
            | Action::NewTiledPluginPane { .. }
            | Action::NewFloatingPluginPane { .. }
            | Action::NewInPlacePluginPane { .. }
    );
    let is_blocking_pane = matches!(action, Action::NewBlockingPane { .. });
    // A blocking tab's pane sets its ID when it is created, so a completion without one means that
    // the command never had a pane. A blocking pane is always sent an `Exit`.
    let must_name_pane = creates_pane || (action.waits_for_command() && !is_blocking_pane);
    let limit = match caller {
        ActionCaller::Cli => completion::cli_completion_timeout(&action),
        // A step that is only slow must not end its macro.
        ActionCaller::Macro => completion::CLI_QUERY_TIMEOUT,
        ActionCaller::Interactive | ActionCaller::Plugin => completion::ACTION_COMPLETION_TIMEOUT,
    };
    // Wait for the operation's completion however long startup takes. A plugin launch
    // can report its identity while resolving, through an overlay slot, or when headless.
    // Blocking panes retain their separate command-exit/unblock-condition wait.
    let wait_forever = creates_pane
        || creates_group
        || action.waits_for_command()
        // Disk flushes and plugin startup can outlast the ordinary action timeout.
        || matches!(action, Action::Reconfigure { .. })
        // Steps can start panes. Only the CLI waits for them; see `dispatch_action`.
        || (caller == ActionCaller::Cli && matches!(action, Action::RunMacro { .. }))
        // The CLI needs the plugin ID or a committed session name, and the next step of a macro
        // the plugin itself. A key binding must stay responsive while the plugin or checkpoint
        // loads.
        || ((cli_client_id.is_some() || caller == ActionCaller::Macro) && matches!(
            action,
            Action::LaunchPlugin { .. } | Action::LaunchOrFocusPlugin { .. } | Action::RenameSession { .. }
        ));
    // A CLI save reports whether it was saved. A key binding has nobody to tell, and must not
    // hold its client's input for the disk.
    let reports_save = matches!(action, Action::SaveSession) && cli_client_id.is_some();

    let (completion_tx, completion_rx) = oneshot::channel();
    let mut should_break = dispatch_action(
        action,
        client_id,
        cli_client_id,
        pane_id,
        &senders,
        default_shell,
        seen_cli_pipes,
        os_input.as_deref(),
        caller,
        key_origin,
        completion_tx,
    )?;
    let mut result = if reports_save {
        wait_for_session_save(
            completion_rx,
            &action_name,
            completion::CLI_SAVE_TIMEOUT,
            &senders.session_checkpoint,
        )
    } else {
        let timeout = (!wait_forever).then_some(limit);
        completion::wait_for_routed_action(completion_rx, &action_name, timeout, caller)
    };
    // A retained source keeps reading keys while its destination stages a repaint.
    // A CLI socket targeting that source still completes its own request.
    if result.switch_source_retained && cli_client_id.is_none_or(|caller| caller == client_id) {
        should_break = false;
    }
    completion::report_action_completion(
        &mut result,
        &action_name,
        must_name_pane,
        creates_group,
        is_blocking_pane,
        cli_client_id,
        os_input.as_deref(),
    );
    Ok((should_break, Some(result)))
}

/// Own the sender only during dispatch. Every branch either transfers it to
/// another thread or drops it on return. Even a new no-op branch cannot hold
/// its own completion channel open during an unbounded wait.
fn dispatch_action(
    action: Action,
    client_id: ClientId,
    cli_client_id: Option<ClientId>,
    pane_id: Option<PaneId>,
    senders: &ThreadSenders,
    default_shell: Option<TerminalAction>,
    seen_cli_pipes: Option<&mut HashSet<String>>,
    os_input: Option<&dyn ClientTransport>,
    caller: ActionCaller,
    key_origin: Option<ClientId>,
    completion_tx: oneshot::Sender<ActionCompletionResult>,
) -> Result<bool> {
    let mut should_break = false;
    let err_context = || format!("failed to route action for client {client_id}");
    match action {
        Action::ToggleTab => {
            senders
                .send_to_screen(ScreenInstruction::ToggleTab(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::Write {
            key_with_modifier,
            bytes: raw_bytes,
            is_kitty_keyboard_protocol,
        } => {
            let completion = caller.input_completion(completion_tx);
            senders
                .send_to_screen(ScreenInstruction::ClearScroll(None, client_id))
                .with_context(err_context)?;
            senders
                .send_to_screen(ScreenInstruction::WriteCharacter(
                    key_with_modifier,
                    raw_bytes,
                    is_kitty_keyboard_protocol,
                    client_id,
                    Some(completion),
                ))
                .with_context(err_context)?;
        },
        Action::WriteChars { chars } => {
            let completion = caller.input_completion(completion_tx);
            senders
                .send_to_screen(ScreenInstruction::ClearScroll(None, client_id))
                .with_context(err_context)?;
            let chars = chars.into_bytes();
            senders
                .send_to_screen(ScreenInstruction::WriteCharacter(
                    None,
                    chars,
                    false,
                    client_id,
                    Some(completion),
                ))
                .with_context(err_context)?;
        },
        Action::WriteToPaneId {
            bytes,
            pane_id,
            key_with_modifier,
        } => {
            senders
                .send_to_screen(ScreenInstruction::ClearScroll(Some(pane_id), client_id))
                .with_context(err_context)?;
            let completion = Some(NotificationEnd::new(completion_tx));
            let instruction = match key_with_modifier {
                Some(key) => {
                    ScreenInstruction::WriteKeyToPaneId(Some(key), bytes, true, pane_id, completion)
                },
                None => ScreenInstruction::WriteToPaneId(bytes, pane_id, completion),
            };
            senders
                .send_to_screen(instruction)
                .with_context(err_context)?;
        },
        Action::WriteCharsToPaneId { chars, pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::ClearScroll(Some(pane_id), client_id))
                .with_context(err_context)?;
            let bytes = chars.into_bytes();
            senders
                .send_to_screen(ScreenInstruction::WriteToPaneId(
                    bytes,
                    pane_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::Paste { chars, pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::ClearScroll(pane_id, client_id))
                .with_context(err_context)?;
            let bytes = chars.into_bytes();
            let mut completion = NotificationEnd::new(completion_tx);
            if matches!(caller, ActionCaller::Interactive | ActionCaller::Macro) {
                completion.complete_when_queued();
            }
            senders
                .send_to_screen(ScreenInstruction::Paste(
                    bytes,
                    pane_id,
                    client_id,
                    Some(completion),
                ))
                .with_context(err_context)?;
        },
        Action::Reconfigure {
            config,
            write_to_disk,
        } => {
            senders
                .send_to_server(ServerInstruction::ReconfigureAllClients {
                    config,
                    write_config_to_disk: write_to_disk,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::SetPaneAgent { pane_id, agent } => {
            senders
                .send_to_screen(ScreenInstruction::SetPaneAgent(
                    pane_id,
                    agent,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::AgentEvent(event) => {
            // To the plugin thread as an ordinary event: subscribers get it through the same
            // permission check as every other piece of session state, and the CLI event
            // stream sees it there. Nothing waits on it - a hook has seconds to live and
            // must never stall the turn it fired in.
            senders
                .send_to_plugin(PluginInstruction::Update(vec![(
                    None,
                    None,
                    Event::AgentEvent(event),
                )]))
                .with_context(err_context)?;
        },
        Action::SetPaneColor { pane_id, fg, bg } => {
            senders
                .send_to_screen(ScreenInstruction::SetPaneColor(
                    pane_id,
                    fg,
                    bg,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::SwitchToMode { input_mode } => {
            senders
                .send_to_server(ServerInstruction::ChangeMode(
                    client_id,
                    input_mode,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::Resize { resize, direction } => {
            let screen_instr = ScreenInstruction::ResizePane {
                target: PaneTarget::Focused(client_id),
                strategy: ResizeStrategy::new(resize, direction),
                completion: Some(NotificationEnd::new(completion_tx)),
            };
            senders
                .send_to_screen(screen_instr)
                .with_context(err_context)?;
        },
        Action::SwitchFocus => {
            senders
                .send_to_screen(ScreenInstruction::SwitchFocus(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FocusNextPane => {
            senders
                .send_to_screen(ScreenInstruction::FocusNextPane(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FocusPreviousPane => {
            senders
                .send_to_screen(ScreenInstruction::FocusPreviousPane(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FocusPaneByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::FocusPaneWithId(
                    pane_id,
                    true,  // should_float_if_hidden
                    false, // should_be_in_place_if_hidden
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FocusPaneTabs => {
            senders
                .send_to_screen(ScreenInstruction::PaneTabsAction(
                    0,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::PreviousPaneTab => {
            senders
                .send_to_screen(ScreenInstruction::PaneTabsAction(
                    -1,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::NextPaneTab => {
            senders
                .send_to_screen(ScreenInstruction::PaneTabsAction(
                    1,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FocusLastPane => {
            senders
                .send_to_screen(ScreenInstruction::FocusLastPane(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::MoveFocus { direction } => {
            let notification_end = Some(NotificationEnd::new(completion_tx));

            let screen_instr = match direction {
                Direction::Left => ScreenInstruction::MoveFocusLeft(client_id, notification_end),
                Direction::Right => ScreenInstruction::MoveFocusRight(client_id, notification_end),
                Direction::Up => ScreenInstruction::MoveFocusUp(client_id, notification_end),
                Direction::Down => ScreenInstruction::MoveFocusDown(client_id, notification_end),
            };
            senders
                .send_to_screen(screen_instr)
                .with_context(err_context)?;
        },
        Action::MoveFocusOrTab { direction } => {
            let notification_end = Some(NotificationEnd::new(completion_tx));

            let screen_instr = match direction {
                Direction::Left => {
                    ScreenInstruction::MoveFocusLeftOrPreviousTab(client_id, notification_end)
                },
                Direction::Right => {
                    ScreenInstruction::MoveFocusRightOrNextTab(client_id, notification_end)
                },
                Direction::Up => ScreenInstruction::SwitchTabNext(client_id, notification_end),
                Direction::Down => ScreenInstruction::SwitchTabPrev(client_id, notification_end),
            };
            senders
                .send_to_screen(screen_instr)
                .with_context(err_context)?;
        },
        Action::MovePane { direction } => {
            let notification_end = Some(NotificationEnd::new(completion_tx));

            let screen_instr = match direction {
                Some(Direction::Left) => ScreenInstruction::MovePane {
                    target: PaneTarget::Focused(client_id),
                    movement: PaneMovement::Direction(Direction::Left),
                    completion: notification_end,
                },
                Some(Direction::Right) => ScreenInstruction::MovePane {
                    target: PaneTarget::Focused(client_id),
                    movement: PaneMovement::Direction(Direction::Right),
                    completion: notification_end,
                },
                Some(Direction::Up) => ScreenInstruction::MovePane {
                    target: PaneTarget::Focused(client_id),
                    movement: PaneMovement::Direction(Direction::Up),
                    completion: notification_end,
                },
                Some(Direction::Down) => ScreenInstruction::MovePane {
                    target: PaneTarget::Focused(client_id),
                    movement: PaneMovement::Direction(Direction::Down),
                    completion: notification_end,
                },
                None => ScreenInstruction::MovePane {
                    target: PaneTarget::Focused(client_id),
                    movement: PaneMovement::Next,
                    completion: notification_end,
                },
            };
            senders
                .send_to_screen(screen_instr)
                .with_context(err_context)?;
        },
        Action::MovePaneBackwards => {
            senders
                .send_to_screen(ScreenInstruction::MovePane {
                    target: PaneTarget::Focused(client_id),
                    movement: PaneMovement::Previous,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ClearScreen => {
            senders
                .send_to_screen(ScreenInstruction::ClearScreen {
                    target: PaneTarget::Focused(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::DumpScreen {
            file_path,
            include_scrollback,
            pane_id,
            ansi,
        } => {
            senders
                .send_to_screen(ScreenInstruction::DumpScreen(Box::new(DumpScreenRequest {
                    file: file_path,
                    client_id,
                    full: include_scrollback,
                    pane_id,
                    completion_tx: Some(NotificationEnd::new(completion_tx)),
                    cli_client_id,
                    ansi,
                })))
                .with_context(err_context)?;
        },
        Action::DumpLayout => {
            let default_shell = match default_shell {
                Some(TerminalAction::RunCommand(run_command)) => Some(run_command.command),
                _ => None,
            };
            senders
                .send_to_screen(ScreenInstruction::DumpLayout(
                    default_shell,
                    cli_client_id.unwrap_or(client_id), // we prefer the cli client here because
                    // this is a cli query and we want to print
                    // it there
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::SaveSession => {
            let mut completion = NotificationEnd::new(completion_tx);
            completion.require_confirmation(SAVE_ENDED_EARLY.into());
            senders
                .send_to_screen(ScreenInstruction::SaveSession(client_id, Some(completion)))
                .with_context(err_context)?;
        },
        Action::EditScrollback { ansi } => {
            senders
                .send_to_screen(ScreenInstruction::EditScrollback {
                    target: PaneTarget::Focused(client_id),
                    ansi,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },

        Action::ScrollUp => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Focused(client_id),
                    motion: ScrollMotion::Up,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ScrollUpAt { position } => {
            senders
                .send_to_screen(ScreenInstruction::ScrollUpAt(
                    position,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ScrollDown => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Focused(client_id),
                    motion: ScrollMotion::Down,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ScrollDownAt { position } => {
            senders
                .send_to_screen(ScreenInstruction::ScrollDownAt(
                    position,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ScrollToBottom => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Focused(client_id),
                    motion: ScrollMotion::ToBottom,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ScrollToTop => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Focused(client_id),
                    motion: ScrollMotion::ToTop,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ScrollToPreviousPrompt => {
            senders
                .send_to_screen(ScreenInstruction::ScrollToPreviousPrompt(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ScrollToNextPrompt => {
            senders
                .send_to_screen(ScreenInstruction::ScrollToNextPrompt(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::SelectCommandAtScrollPosition => {
            senders
                .send_to_screen(ScreenInstruction::SelectCommandAtScrollPosition(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::CopyLastCommandOutput => {
            senders
                .send_to_screen(ScreenInstruction::CopyLastCommandOutput(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::MoveTextSelection { direction } => {
            senders
                .send_to_screen(ScreenInstruction::MoveTextSelection(
                    direction,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::SwapTextSelectionEnds => {
            senders
                .send_to_screen(ScreenInstruction::SwapTextSelectionEnds(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::PanPane { direction } => {
            senders
                .send_to_screen(ScreenInstruction::PanPane(
                    direction,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FollowPaneCursor => {
            senders
                .send_to_screen(ScreenInstruction::FollowPaneCursor(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::MoveNotificationSelection { direction } => {
            senders
                .send_to_screen(ScreenInstruction::MoveNotificationSelection(
                    direction,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ActivateNotification => {
            senders
                .send_to_screen(ScreenInstruction::ActivateNotification(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ActivateLastNotification => {
            senders
                .send_to_screen(ScreenInstruction::ActivateLastNotification(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ReturnFromNotification => {
            senders
                .send_to_screen(ScreenInstruction::ReturnFromNotification(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ToggleNotificationDetail => {
            senders
                .send_to_screen(ScreenInstruction::ToggleNotificationDetail(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::PageScrollUp => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Focused(client_id),
                    motion: ScrollMotion::PageUp,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::PageScrollDown => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Focused(client_id),
                    motion: ScrollMotion::PageDown,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::HalfPageScrollUp => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Focused(client_id),
                    motion: ScrollMotion::HalfPageUp,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::HalfPageScrollDown => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Focused(client_id),
                    motion: ScrollMotion::HalfPageDown,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ToggleFocusFullscreen => {
            senders
                .send_to_screen(ScreenInstruction::ToggleFullscreen {
                    target: PaneTarget::Focused(client_id),
                    no_ui: false,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ToggleFocusNoUiFullscreen => {
            senders
                .send_to_screen(ScreenInstruction::ToggleFullscreen {
                    target: PaneTarget::Focused(client_id),
                    no_ui: true,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ToggleCommandPalette => {
            senders
                .send_to_screen(ScreenInstruction::ToggleCommandPalette(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::OpenAgents => {
            senders
                .send_to_screen(ScreenInstruction::OpenAgents(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::RunMacro { name, args } => {
            // A key must not wait for every step. Failures also show as notifications.
            let completion =
                (caller == ActionCaller::Cli).then(|| NotificationEnd::new(completion_tx));
            senders
                .send_to_screen(ScreenInstruction::RunMacro {
                    client_id,
                    name,
                    args,
                    completion,
                })
                .with_context(err_context)?;
        },
        Action::OpenSessions => {
            senders
                .send_to_screen(ScreenInstruction::OpenSessions(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::TogglePaneFrames => {
            senders
                .send_to_screen(ScreenInstruction::TogglePaneFrames(Some(
                    NotificationEnd::new(completion_tx),
                )))
                .with_context(err_context)?;
        },
        Action::SetPaneFrameStyle(pane_frame_style) => {
            senders
                .send_to_screen(ScreenInstruction::SetPaneFrameStyle(
                    pane_frame_style,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::NewPane {
            direction,
            pane_name,
            start_suppressed,
        } => {
            panes::new_pane(
                direction,
                pane_name,
                start_suppressed,
                senders,
                &default_shell,
                client_id,
                completion_tx,
            )?;
        },
        Action::NewBlockingPane {
            placement,
            pane_name,
            command,
            unblock_condition,
            near_current_pane,
            no_focus,
            tab_id,
        } => {
            panes::new_blocking_pane(
                placement,
                pane_name,
                command,
                unblock_condition,
                near_current_pane,
                no_focus,
                tab_id,
                senders,
                &default_shell,
                client_id,
                pane_id,
                completion_tx,
            )?;
        },
        Action::EditFile {
            payload: open_file_payload,
            direction: split_direction,
            floating: should_float,
            in_place: should_open_in_place,
            close_replaced_pane,
            start_suppressed,
            placement,
            near_current_pane,
            no_focus,
            tab_id,
        } => {
            panes::edit_file(
                open_file_payload,
                split_direction,
                should_float,
                should_open_in_place,
                close_replaced_pane,
                start_suppressed,
                placement,
                near_current_pane,
                no_focus,
                tab_id,
                senders,
                client_id,
                pane_id,
                completion_tx,
            )?;
        },
        Action::SwitchModeForAllClients { input_mode } => {
            // ModeUpdate broadcast is handled by the screen thread via
            // change_mode_for_all_clients() -> change_mode() -> update_input_modes()
            senders
                .send_to_server(ServerInstruction::ChangeModeForAllClients(input_mode))
                .with_context(err_context)?;

            senders
                .send_to_screen(ScreenInstruction::ChangeModeForAllClients(
                    input_mode,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::NewFloatingPane {
            command: run_command,
            pane_name: name,
            placement,
            near_current_pane,
            no_focus,
            tab_id,
        } => {
            panes::new_floating_pane(
                run_command,
                name,
                placement,
                near_current_pane,
                no_focus,
                tab_id,
                senders,
                &default_shell,
                client_id,
                pane_id,
                completion_tx,
            )?;
        },
        Action::NewInPlacePane {
            command: run_command,
            pane_name: name,
            near_current_pane,
            no_focus,
            pane_id_to_replace,
            close_replaced_pane,
            tab_id,
        } => {
            panes::new_in_place_pane(
                run_command,
                name,
                near_current_pane,
                no_focus,
                pane_id_to_replace,
                close_replaced_pane,
                tab_id,
                senders,
                &default_shell,
                client_id,
                pane_id,
                completion_tx,
            )?;
        },
        Action::NewStackedPane {
            command: run_command,
            pane_name: name,
            near_current_pane,
            no_focus,
            tab_id,
        } => {
            panes::new_stacked_pane(
                run_command,
                name,
                near_current_pane,
                no_focus,
                tab_id,
                senders,
                &default_shell,
                client_id,
                pane_id,
                completion_tx,
            )?;
        },
        Action::NewTiledPane {
            direction,
            command: run_command,
            pane_name: name,
            near_current_pane,
            no_focus,
            borderless,
            tab_id,
        } => {
            panes::new_tiled_pane(
                direction,
                run_command,
                name,
                near_current_pane,
                no_focus,
                borderless,
                tab_id,
                senders,
                &default_shell,
                client_id,
                pane_id,
                completion_tx,
            )?;
        },
        Action::TogglePaneEmbedOrFloating => {
            senders
                .send_to_screen(ScreenInstruction::TogglePaneEmbedOrFloating {
                    target: PaneTarget::Focused(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ToggleFloatingPanes => {
            senders
                .send_to_screen(ScreenInstruction::ToggleFloatingPanes {
                    tab: TabTarget::Focused(client_id),
                    default_shell: default_shell.clone(),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::PaneNameInput { input } => {
            senders
                .send_to_screen(ScreenInstruction::UpdatePaneName(
                    input,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::UndoRenamePane => {
            senders
                .send_to_screen(ScreenInstruction::UndoRenamePane {
                    target: PaneTarget::Focused(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::Run {
            command,
            near_current_pane,
            no_focus,
        } => {
            let run_cmd = Some(TerminalAction::RunCommand(command.clone().into()));
            let client_tab_index_or_paneid =
                new_pane_routing(no_focus, near_current_pane, None, pane_id, client_id);
            senders
                .send_to_pty(PtyInstruction::SpawnTerminal(
                    run_cmd,
                    None,
                    NewPanePlacement::Tiled {
                        direction: command.direction,
                        borderless: None,
                    },
                    false,
                    client_tab_index_or_paneid,
                    Some(NotificationEnd::new(completion_tx)),
                    false, // set_blocking
                ))
                .with_context(err_context)?;
        },
        Action::CloseFocus => {
            senders
                .send_to_screen(ScreenInstruction::CloseFocus {
                    target: PaneTarget::Focused(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::NewTab {
            layout_source: _,
            unresolved_layout_dir: _,
            tiled_layout: tab_layout,
            floating_layouts: floating_panes_layout,
            swap_tiled_layouts,
            swap_floating_layouts,
            tab_name,
            should_change_focus_to_new_tab,
            cwd,
            initial_panes,
            first_pane_unblock_condition,
        } => {
            let shell = default_shell.clone();
            // Construct completion_tx conditionally
            let (completion_tx, block_on_first_terminal) = if let Some(condition) =
                first_pane_unblock_condition
            {
                let notification = NotificationEnd::new_with_condition(completion_tx, condition);
                (notification, true)
            } else {
                (NotificationEnd::new(completion_tx), false)
            };

            senders
                .send_to_screen(ScreenInstruction::NewTab(Box::new(NewTabRequest {
                    cwd,
                    default_shell: shell,
                    layout: tab_layout,
                    floating_panes_layout,
                    tab_name,
                    swap_layouts: (swap_tiled_layouts, swap_floating_layouts),
                    initial_panes,
                    block_on_first_terminal,
                    should_change_focus_to_new_tab,
                    client_id,
                    completion_tx: Some(completion_tx),
                })))
                .with_context(err_context)?;
        },
        action @ (Action::NewTabGroup
        | Action::NewNamedTabGroup { .. }
        | Action::GoToTabGroupName { .. }
        | Action::RenameCurrentTabGroup { .. }
        | Action::CloseCurrentTabGroup
        | Action::ListTabGroups { .. }
        | Action::CurrentTabGroupInfo { .. }
        | Action::GoToNextTabGroup
        | Action::MovePaneToNextTabGroup
        | Action::MovePaneToPreviousTabGroup
        | Action::GoToPreviousTabGroup
        | Action::GoToTabInGroup { .. }
        | Action::SwitchTabGroup { .. }
        | Action::RenameTabGroup { .. }
        | Action::CloseTabGroup { .. }) => {
            senders
                .send_to_screen(ScreenInstruction::TabGroup(
                    action,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::GoToNextTab => {
            senders
                .send_to_screen(ScreenInstruction::SwitchTabNext(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::GoToPreviousTab => {
            senders
                .send_to_screen(ScreenInstruction::SwitchTabPrev(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ToggleActiveSyncTab => {
            senders
                .send_to_screen(ScreenInstruction::ToggleActiveSyncTab {
                    tab: TabTarget::Focused(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::CloseTab => {
            senders
                .send_to_screen(ScreenInstruction::CloseTab {
                    tab: TabTarget::Focused(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::GoToTab { index } => {
            senders
                .send_to_screen(ScreenInstruction::GoToTab {
                    tab: TabTarget::Number(index),
                    client: Some(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::GoToTabName { name, create } => {
            let shell = default_shell.clone();
            senders
                .send_to_screen(ScreenInstruction::GoToTabName(
                    name,
                    shell,
                    create,
                    Some(client_id),
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::TabNameInput { input } => {
            senders
                .send_to_screen(ScreenInstruction::UpdateTabName(
                    input,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::UndoRenameTab => {
            senders
                .send_to_screen(ScreenInstruction::UndoRenameTab {
                    tab: TabTarget::Focused(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::GoToTabById { id } => {
            senders
                .send_to_screen(ScreenInstruction::GoToTab {
                    tab: TabTarget::Id(id),
                    client: Some(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::CloseTabById { id } => {
            senders
                .send_to_screen(ScreenInstruction::CloseTab {
                    tab: TabTarget::Id(id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::RenameTabById { id, name } => {
            senders
                .send_to_screen(ScreenInstruction::RenameTab {
                    tab: TabTarget::Id(id),
                    name: name.into_bytes(),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::MoveTab { direction } => {
            let screen_instr = match direction {
                Direction::Left | Direction::Up => ScreenInstruction::MoveTab {
                    tab: TabTarget::Focused(client_id),
                    direction: Direction::Left,
                    completion: Some(NotificationEnd::new(completion_tx)),
                },
                Direction::Right | Direction::Down => ScreenInstruction::MoveTab {
                    tab: TabTarget::Focused(client_id),
                    direction: Direction::Right,
                    completion: Some(NotificationEnd::new(completion_tx)),
                },
            };
            senders
                .send_to_screen(screen_instr)
                .with_context(err_context)?;
        },
        // A keybinding is client input with neither an originating pane nor a CLI client.
        // Plugin quits stay immediate even without a pane, including the confirmation plugin's.
        //
        // The modal itself is built on the screen thread rather than here: it carries whatever
        // the plugins asked to have said about a quit, and those notices live there.
        Action::Quit
            if caller != ActionCaller::Plugin && pane_id.is_none() && cli_client_id.is_none() =>
        {
            senders
                .send_to_screen(ScreenInstruction::ConfirmQuit(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::Quit => {
            senders
                .send_to_server(ServerInstruction::ClientExit(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
            should_break = true;
        },
        Action::Detach => {
            senders
                .send_to_server(ServerInstruction::DetachSession(
                    vec![client_id],
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
            should_break = true;
        },
        Action::SetDarkTheme => {
            senders
                .send_to_screen(ScreenInstruction::SetDarkTheme(Some(NotificationEnd::new(
                    completion_tx,
                ))))
                .with_context(err_context)?;
        },
        Action::SetLightTheme => {
            senders
                .send_to_screen(ScreenInstruction::SetLightTheme(Some(
                    NotificationEnd::new(completion_tx),
                )))
                .with_context(err_context)?;
        },
        Action::ToggleTheme => {
            senders
                .send_to_screen(ScreenInstruction::ToggleTheme(Some(NotificationEnd::new(
                    completion_tx,
                ))))
                .with_context(err_context)?;
        },
        Action::WarpPane {
            pane_id,
            to_session,
            placement,
        } => {
            let (result, hold) = yinz_bus::warp::warp_pane_to_session(
                senders,
                client_id,
                pane_id,
                &senders.session.current(),
                &to_session,
                placement,
                yinz_bus::warp::WARP_TIMEOUT,
            );
            match result {
                Ok(message) => send_output_to_client(cli_client_id, os_input, vec![message]),
                Err(message) => send_error_to_client(cli_client_id, os_input, &message),
            }
            // Only now may a source this warp emptied shut down: a session that
            // pulled the pane reads its goodbye as a failure.
            drop(hold);
        },
        Action::AdoptPane { payload, placement } => {
            match yinz_bus::warp::adopt_pane_here_with_recovery(
                senders,
                client_id,
                payload,
                placement,
                None,
                yinz_bus::warp::WARP_TIMEOUT,
            ) {
                Ok(message) => send_output_to_client(cli_client_id, os_input, vec![message]),
                Err(error) => {
                    completion::send_adoption_error_to_client(cli_client_id, os_input, error)
                },
            }
        },
        Action::WarpTab { tab_id, to_session } => {
            let (result, hold) = yinz_bus::warp::warp_tab_to_session(
                senders,
                client_id,
                tab_id,
                &senders.session.current(),
                &to_session,
                yinz_bus::warp::WARP_TIMEOUT,
            );
            match result {
                Ok(message) => send_output_to_client(cli_client_id, os_input, vec![message]),
                Err(message) => send_error_to_client(cli_client_id, os_input, &message),
            }
            // As for `WarpPane`: the answer goes out before a source this warp emptied ends.
            drop(hold);
        },
        Action::AdoptTab { payload } => {
            match yinz_bus::warp::adopt_tab_here_with_recovery(
                senders,
                client_id,
                payload,
                None,
                yinz_bus::warp::WARP_TIMEOUT,
            ) {
                Ok(message) => send_output_to_client(cli_client_id, os_input, vec![message]),
                Err(error) => {
                    completion::send_adoption_error_to_client(cli_client_id, os_input, error)
                },
            }
        },
        Action::WarpTabFrom {
            from_session,
            tab_id,
        } => {
            // Handed straight on to the source session, which does all of it —
            // including connecting back into this server to deliver the tab,
            // which our own route and pty threads then handle.
            let pulled = senders
                .context()
                .map_err(|error| format!("{error:#}"))
                .and_then(|context| {
                    yinz_bus::warp::warp_tab_from_session(
                        context.paths.socket_dir(),
                        &senders.session.current(),
                        &from_session,
                        tab_id,
                        yinz_bus::warp::WARP_PULL_TIMEOUT,
                    )
                });
            match pulled {
                Ok(message) => send_output_to_client(cli_client_id, os_input, vec![message]),
                Err(message) => send_error_to_client(cli_client_id, os_input, &message),
            }
        },
        Action::SwitchSession {
            name,
            tab_position,
            pane_id,
            layout,
            cwd,
        } => {
            let current_session_name = senders.session.current();
            if name != current_session_name {
                let connect_to_session = SessionConnection {
                    name: Some(name.clone()),
                    tab_position,
                    pane_id,
                    layout: layout.clone(),
                    cwd: cwd.clone(),
                };
                senders
                    .send_to_server(ServerInstruction::SwitchSession(
                        connect_to_session,
                        client_id,
                        Some(NotificationEnd::new(completion_tx)),
                    ))
                    .with_context(err_context)?;
                should_break = true;
            }
        },
        Action::MouseEvent { event } => {
            senders
                .send_to_screen(ScreenInstruction::MouseEvent(
                    event,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::Copy => {
            senders
                .send_to_screen(ScreenInstruction::Copy(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        // These two deprecated actions are no-ops.
        Action::Confirm | Action::Deny => {},
        Action::SkipConfirm { action } => {
            if *action == Action::Quit {
                senders
                    .send_to_server(ServerInstruction::ClientExit(client_id, None))
                    .with_context(err_context)?;
                should_break = true;
            }
        },
        Action::NoOp => {},
        Action::SearchInput { input } => {
            senders
                .send_to_screen(ScreenInstruction::UpdateSearch(
                    input,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::Search { direction } => {
            let notification_end = Some(NotificationEnd::new(completion_tx));

            let instruction = match direction {
                SearchDirection::Down => ScreenInstruction::SearchDown(client_id, notification_end),
                SearchDirection::Up => ScreenInstruction::SearchUp(client_id, notification_end),
            };
            senders
                .send_to_screen(instruction)
                .with_context(err_context)?;
        },
        Action::SearchToggleOption { option } => {
            let notification_end = Some(NotificationEnd::new(completion_tx));

            let instruction = match option {
                SearchOption::CaseSensitivity => {
                    ScreenInstruction::SearchToggleCaseSensitivity(client_id, notification_end)
                },
                SearchOption::WholeWord => {
                    ScreenInstruction::SearchToggleWholeWord(client_id, notification_end)
                },
                SearchOption::Wrap => {
                    ScreenInstruction::SearchToggleWrap(client_id, notification_end)
                },
            };
            senders
                .send_to_screen(instruction)
                .with_context(err_context)?;
        },
        Action::ToggleMouseMode => {}, // Handled client side
        Action::PreviousSwapLayout => {
            senders
                .send_to_screen(ScreenInstruction::SwapLayout {
                    tab: TabTarget::Focused(client_id),
                    direction: SwapDirection::Previous,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::NextSwapLayout => {
            senders
                .send_to_screen(ScreenInstruction::SwapLayout {
                    tab: TabTarget::Focused(client_id),
                    direction: SwapDirection::Next,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::OverrideLayout {
            tabs,
            retain_existing_terminal_panes,
            retain_existing_plugin_panes,
            apply_only_to_active_tab,
            // `validate_action_layout` refused an unresolved layout above.
            unresolved_layout: _,
            layout_source: _,
        } => {
            let cwd = None;
            let shell = default_shell.clone();

            senders
                .send_to_screen(ScreenInstruction::OverrideLayout(Box::new(
                    OverrideLayoutRequest {
                        cwd,
                        default_shell: shell,
                        tab_layouts: tabs,
                        retain_existing_terminal_panes,
                        retain_existing_plugin_panes,
                        apply_only_to_focused_tab: apply_only_to_active_tab,
                        client_id,
                        completion_tx: Some(NotificationEnd::new(completion_tx)),
                    },
                )))
                .with_context(err_context)?;
        },
        Action::QueryTabNames => {
            senders
                .send_to_screen(ScreenInstruction::QueryTabNames(
                    cli_client_id.unwrap_or(client_id),
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::NewTiledPluginPane {
            plugin: run_plugin,
            pane_name: name,
            skip_cache,
            cwd,
            no_focus,
            tab_id,
        } => {
            senders
                .send_to_screen(ScreenInstruction::NewTiledPluginPane(Box::new(
                    NewTiledPluginPaneRequest {
                        run_plugin,
                        pane_title: name,
                        skip_cache,
                        cwd,
                        client_id,
                        completion_tx: Some(NotificationEnd::new(completion_tx)),
                        explicit_tab_id: tab_id,
                        no_focus,
                    },
                )))
                .with_context(err_context)?;
        },
        Action::NewFloatingPluginPane {
            plugin: run_plugin,
            pane_name: name,
            skip_cache,
            cwd,
            placement,
            no_focus,
            tab_id,
        } => {
            senders
                .send_to_screen(ScreenInstruction::NewFloatingPluginPane(Box::new(
                    NewFloatingPluginPaneRequest {
                        run_plugin,
                        pane_title: name,
                        skip_cache,
                        cwd,
                        placement,
                        client_id,
                        completion_tx: Some(NotificationEnd::new(completion_tx)),
                        explicit_tab_id: tab_id,
                        no_focus,
                    },
                )))
                .with_context(err_context)?;
        },
        Action::NewInPlacePluginPane {
            pane_id_to_replace,
            plugin: run_plugin,
            pane_name: name,
            skip_cache,
            close_replaced_pane,
            no_focus,
            tab_id,
        } => {
            if let Some(pane_id) = pane_id_to_replace.or(pane_id) {
                senders
                    .send_to_screen(ScreenInstruction::NewInPlacePluginPane(Box::new(
                        NewInPlacePluginPaneRequest {
                            run_plugin,
                            pane_title: name,
                            pane_id_to_replace: pane_id,
                            skip_cache,
                            close_replaced_pane,
                            client_id,
                            completion_tx: Some(NotificationEnd::new(completion_tx)),
                            explicit_tab_id: tab_id,
                            no_focus,
                        },
                    )))
                    .with_context(err_context)?;
            } else {
                log::error!("Must have pane_id in order to open in place pane");
            }
        },
        Action::StartOrReloadPlugin { plugin: run_plugin } => {
            senders
                .send_to_screen(ScreenInstruction::StartOrReloadPluginPane(
                    run_plugin,
                    None,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::LaunchOrFocusPlugin {
            plugin: run_plugin,
            should_float,
            move_to_focused_tab,
            should_open_in_place,
            close_replaced_pane,
            skip_cache,
            tab_id,
        } => {
            senders
                .send_to_screen(ScreenInstruction::LaunchOrFocusPlugin(Box::new(
                    LaunchOrFocusPluginRequest {
                        run_plugin,
                        should_float,
                        move_to_focused_tab,
                        should_open_in_place,
                        close_replaced_pane,
                        pane_id_to_replace: pane_id,
                        skip_cache,
                        client_id,
                        completion_tx: Some(NotificationEnd::new(completion_tx)),
                        explicit_tab_id: tab_id,
                    },
                )))
                .with_context(err_context)?;
        },
        Action::LaunchPlugin {
            plugin: run_plugin,
            should_float,
            should_open_in_place,
            close_replaced_pane,
            skip_cache,
            cwd,
            no_focus,
            tab_id,
        } => {
            senders
                .send_to_screen(ScreenInstruction::LaunchPlugin(Box::new(
                    LaunchPluginRequest {
                        run_plugin,
                        should_float,
                        should_open_in_place,
                        close_replaced_pane,
                        pane_id_to_replace: pane_id,
                        skip_cache,
                        cwd,
                        client_id,
                        completion_tx: Some(NotificationEnd::new(completion_tx)),
                        explicit_tab_id: tab_id,
                        no_focus,
                        overlay_placement: None,
                    },
                )))
                .with_context(err_context)?;
        },
        Action::CloseTerminalPane {
            pane_id: terminal_pane_id,
        } => {
            senders
                .send_to_screen(ScreenInstruction::ClosePane(
                    PaneId::Terminal(terminal_pane_id),
                    None, // we send None here so that the terminal pane would be closed anywhere
                    // in the app, not just in the client's tab
                    Some(NotificationEnd::new(completion_tx)),
                    None,
                ))
                .with_context(err_context)?;
        },
        Action::ClosePluginPane {
            pane_id: plugin_pane_id,
        } => {
            senders
                .send_to_screen(ScreenInstruction::ClosePane(
                    PaneId::Plugin(plugin_pane_id),
                    None, // we send None here so that the terminal pane would be closed anywhere
                    // in the app, not just in the client's tab
                    Some(NotificationEnd::new(completion_tx)),
                    None,
                ))
                .with_context(err_context)?;
        },
        Action::FocusTerminalPaneWithId {
            pane_id,
            should_float_if_hidden,
            should_be_in_place_if_hidden,
        } => {
            senders
                .send_to_screen(ScreenInstruction::FocusPaneWithId(
                    PaneId::Terminal(pane_id),
                    should_float_if_hidden,
                    should_be_in_place_if_hidden,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FocusPluginPaneWithId {
            pane_id,
            should_float_if_hidden,
            should_be_in_place_if_hidden,
        } => {
            senders
                .send_to_screen(ScreenInstruction::FocusPaneWithId(
                    PaneId::Plugin(pane_id),
                    should_float_if_hidden,
                    should_be_in_place_if_hidden,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::RenameTerminalPane {
            pane_id,
            name: name_bytes,
        } => {
            senders
                .send_to_screen(ScreenInstruction::RenamePane {
                    target: PaneTarget::PaneUnreported(PaneId::Terminal(pane_id)),
                    name: name_bytes,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::RenamePluginPane {
            pane_id,
            name: name_bytes,
        } => {
            senders
                .send_to_screen(ScreenInstruction::RenamePane {
                    target: PaneTarget::PaneUnreported(PaneId::Plugin(pane_id)),
                    name: name_bytes,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::RenameTab {
            tab_index: tab_position,
            name: name_bytes,
        } => {
            senders
                .send_to_screen(ScreenInstruction::RenameTab {
                    tab: TabTarget::Number(tab_position),
                    name: name_bytes,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::BreakPane => {
            senders
                .send_to_screen(ScreenInstruction::BreakPane(
                    default_shell.clone(),
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::BreakPaneRight => {
            senders
                .send_to_screen(ScreenInstruction::BreakPaneRight(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::BreakPaneLeft => {
            senders
                .send_to_screen(ScreenInstruction::BreakPaneLeft(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FocusHostSession => {
            senders
                .send_to_screen(ScreenInstruction::FocusHostSession(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::FocusGuestSession => {
            senders
                .send_to_screen(ScreenInstruction::FocusGuestSession(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ToggleHostFullscreen => {
            senders
                .send_to_screen(ScreenInstruction::ToggleHostFullscreen(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::RenameSession { name } => {
            senders
                .send_to_screen(ScreenInstruction::RenameSession(
                    name,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::Notify(text) => {
            let completion = Some(NotificationEnd::new(completion_tx));
            let instruction = match pane_id.filter(|_| caller == ActionCaller::Plugin) {
                Some(PaneId::Plugin(plugin_id)) => ScreenInstruction::PluginNotify {
                    text,
                    pane_id: None,
                    on_click: None,
                    plugin_id,
                    completion,
                },
                _ => ScreenInstruction::Notify(text, pane_id, None, completion),
            };
            senders
                .send_to_screen(instruction)
                .with_context(err_context)?;
        },
        Action::CliPipe {
            focus_plugin,
            pipe_id,
            mut name,
            payload,
            plugin,
            args,
            configuration,
            floating,
            in_place,
            skip_cache,
            cwd,
            pane_title,
            ..
        } => {
            // The plugin owns pipe completion.
            let is_eof = if let Some(seen_cli_pipes) = seen_cli_pipes {
                let is_new = seen_cli_pipes.insert(pipe_id.clone());
                if is_new {
                    senders
                        .send_to_server(ServerInstruction::AssociatePipeWithClient {
                            pipe_id: pipe_id.clone(),
                            client_id: cli_client_id.unwrap_or(client_id),
                        })
                        .with_context(err_context)?;
                }
                !is_new && payload.is_none()
            } else {
                false
            };
            if let Some(name) = name.take() {
                let should_open_in_place = in_place.unwrap_or(false);
                if should_open_in_place && pane_id.is_none() {
                    log::error!("Was asked to open a new plugin in-place, but cannot identify the pane id... is the YINZ_PANE_ID variable set?");
                }
                let pane_id_to_replace = if should_open_in_place { pane_id } else { None };
                senders
                    .send_to_plugin(PluginInstruction::CliPipe {
                        focus_plugin,
                        pipe_id,
                        name,
                        payload,
                        is_eof,
                        plugin,
                        args,
                        configuration,
                        floating,
                        pane_id_to_replace,
                        cwd,
                        pane_title,
                        skip_cache,
                        cli_client_id: cli_client_id.unwrap_or(client_id),
                        target_client_id: client_id,
                        source_pane_id: pane_id,
                    })
                    .with_context(err_context)?;
            } else {
                log::error!("Message must have a name");
            }
        },
        Action::KeybindPipe {
            mut name,
            payload,
            plugin,
            args,
            mut configuration,
            floating,
            in_place,
            skip_cache,
            cwd,
            pane_title,
            launch_new,
            plugin_id,
            ..
        } => {
            if let Some(name) = name.take() {
                let should_open_in_place = in_place.unwrap_or(false);
                let pane_id_to_replace = if should_open_in_place { pane_id } else { None };
                if launch_new && plugin_id.is_none() {
                    // we do this to make sure the plugin is unique (has a unique configuration parameter)
                    configuration
                        .get_or_insert_with(BTreeMap::new)
                        .insert("_yinz_id".to_owned(), Uuid::new_v4().to_string());
                }
                // MessagePlugin bypasses Screen's launch path. Snapshot focus before
                // the pipe can start a build and release the next input action.
                let mut completion = NotificationEnd::new(completion_tx);
                if should_open_in_place
                    && pane_id.is_none()
                    && plugin.is_some()
                    && plugin_id.is_none()
                {
                    let (response_channel, focus) = crossbeam::channel::bounded(1);
                    senders
                        .send_to_screen(ScreenInstruction::GetFocusedPaneInfo {
                            client_id,
                            response_channel,
                        })
                        .with_context(err_context)?;
                    match focus.recv_timeout(completion::ACTION_COMPLETION_TIMEOUT) {
                        Ok(yinz_types::data::GetFocusedPaneInfoResponse::Ok {
                            pane_id, ..
                        }) => {
                            completion.plugin_build_target = Some(pane_id);
                        },
                        Ok(yinz_types::data::GetFocusedPaneInfoResponse::Err(_)) => {},
                        Err(error) => log::warn!(
                            "Cannot snapshot MessagePlugin focus for {client_id}: {error}"
                        ),
                    }
                }
                senders
                    .send_to_plugin(PluginInstruction::KeybindPipe {
                        key_origin,
                        name,
                        payload,
                        plugin,
                        args,
                        configuration,
                        floating,
                        should_open_in_place,
                        pane_id_to_replace,
                        cwd,
                        pane_title,
                        skip_cache,
                        cli_client_id: client_id,
                        plugin_and_client_id: plugin_id.map(|plugin_id| (plugin_id, client_id)),
                        notification_end: Some(completion),
                    })
                    .with_context(err_context)?;
            } else {
                log::error!("Message must have a name");
            }
        },
        Action::ListClients => {
            let default_shell = match default_shell {
                Some(TerminalAction::RunCommand(run_command)) => Some(run_command.command),
                _ => None,
            };
            senders
                .send_to_screen(ScreenInstruction::ListClientsMetadata(
                    default_shell,
                    cli_client_id.unwrap_or(client_id), // we prefer the cli client here because
                    // this is a cli query and we want to print
                    // it there
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ListPanes {
            show_tab,
            show_command,
            show_state,
            show_geometry,
            show_all,
            output_json,
            omit_commands,
        } => {
            queries::list_panes(
                show_tab,
                show_command,
                show_state,
                show_geometry,
                show_all,
                output_json,
                omit_commands,
                senders,
                cli_client_id,
                os_input,
                client_id,
            )?;
            drop(NotificationEnd::new(completion_tx));
        },
        Action::ListTabs {
            show_state,
            show_dimensions,
            show_panes,
            show_layout,
            show_all,
            output_json,
        } => {
            queries::list_tabs(
                show_state,
                show_dimensions,
                show_panes,
                show_layout,
                show_all,
                output_json,
                senders,
                client_id,
                cli_client_id,
                os_input,
            )?;
            drop(NotificationEnd::new(completion_tx));
        },
        Action::CurrentTabInfo { output_json } => {
            queries::current_tab_info(output_json, senders, client_id, cli_client_id, os_input)?;
            drop(NotificationEnd::new(completion_tx));
        },
        Action::TogglePanePinned => {
            senders
                .send_to_screen(ScreenInstruction::TogglePanePinned {
                    target: PaneTarget::Focused(client_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::StackPanes {
            pane_ids: pane_ids_to_stack,
        } => {
            senders
                .send_to_screen(ScreenInstruction::StackPanes(
                    pane_ids_to_stack,
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ChangeFloatingPaneCoordinates {
            pane_id,
            coordinates,
        } => {
            senders
                .send_to_screen(ScreenInstruction::ChangeFloatingPanesCoordinates(
                    vec![(pane_id, coordinates)],
                    true,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::TogglePaneBorderless { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::TogglePaneBorderless(
                    pane_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::SetPaneBorderless {
            pane_id,
            borderless,
        } => {
            senders
                .send_to_screen(ScreenInstruction::SetPaneBorderless(
                    pane_id,
                    borderless,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::TogglePaneInGroup => {
            senders
                .send_to_screen(ScreenInstruction::TogglePaneInGroup(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ToggleGroupMarking => {
            senders
                .send_to_screen(ScreenInstruction::ToggleGroupMarking(
                    client_id,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::ShowFloatingPanes { tab_id } => {
            senders
                .send_to_screen(ScreenInstruction::ShowFloatingPanes {
                    client_id,
                    tab_id,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::HideFloatingPanes { tab_id } => {
            senders
                .send_to_screen(ScreenInstruction::HideFloatingPanes {
                    client_id,
                    tab_id,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::AreFloatingPanesVisible { tab_id } => {
            senders
                .send_to_screen(ScreenInstruction::AreFloatingPanesVisible {
                    client_id,
                    tab_id,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        // Pane-targeting CLI-only variants
        Action::ScrollUpByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Pane(pane_id),
                    motion: ScrollMotion::Up,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ScrollDownByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Pane(pane_id),
                    motion: ScrollMotion::Down,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ScrollToTopByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Pane(pane_id),
                    motion: ScrollMotion::ToTop,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ScrollToBottomByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Pane(pane_id),
                    motion: ScrollMotion::ToBottom,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::PageScrollUpByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Pane(pane_id),
                    motion: ScrollMotion::PageUp,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::PageScrollDownByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Pane(pane_id),
                    motion: ScrollMotion::PageDown,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::HalfPageScrollUpByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Pane(pane_id),
                    motion: ScrollMotion::HalfPageUp,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::HalfPageScrollDownByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::Scroll {
                    target: PaneTarget::Pane(pane_id),
                    motion: ScrollMotion::HalfPageDown,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ResizeByPaneId {
            pane_id,
            resize,
            direction,
        } => {
            let resize_strategy = ResizeStrategy::new(resize, direction);
            senders
                .send_to_screen(ScreenInstruction::ResizePane {
                    target: PaneTarget::Pane(pane_id),
                    strategy: resize_strategy,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::MovePaneByPaneId { pane_id, direction } => {
            senders
                .send_to_screen(ScreenInstruction::MovePane {
                    target: PaneTarget::Pane(pane_id),
                    movement: PaneMovement::next_or(direction),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::MovePaneBackwardsByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::MovePane {
                    target: PaneTarget::Pane(pane_id),
                    movement: PaneMovement::Previous,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ClearScreenByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::ClearScreen {
                    target: PaneTarget::Pane(pane_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::EditScrollbackByPaneId { pane_id, ansi } => {
            senders
                .send_to_screen(ScreenInstruction::EditScrollback {
                    target: PaneTarget::Pane(pane_id),
                    ansi,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ToggleFocusFullscreenByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::ToggleFullscreen {
                    target: PaneTarget::Pane(pane_id),
                    no_ui: false,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ToggleFocusNoUiFullscreenByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::ToggleFullscreen {
                    target: PaneTarget::Pane(pane_id),
                    no_ui: true,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::TogglePaneEmbedOrFloatingByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::TogglePaneEmbedOrFloating {
                    target: PaneTarget::Pane(pane_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ClosePaneByRef { pane_ref } => {
            senders
                .send_to_screen(ScreenInstruction::ClosePaneByRef(
                    pane_ref,
                    Some(NotificationEnd::new(completion_tx)),
                ))
                .with_context(err_context)?;
        },
        Action::CloseFocusByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::CloseFocus {
                    target: PaneTarget::Pane(pane_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::RenamePaneByPaneId { pane_id, name } => {
            let instruction = match pane_id {
                Some(pane_id) => ScreenInstruction::RenamePane {
                    target: PaneTarget::Pane(pane_id),
                    name,
                    completion: Some(NotificationEnd::new(completion_tx)),
                },
                None => ScreenInstruction::RenamePane {
                    target: PaneTarget::Focused(client_id),
                    name,
                    completion: Some(NotificationEnd::new(completion_tx)),
                },
            };
            senders
                .send_to_screen(instruction)
                .with_context(err_context)?;
        },
        Action::UndoRenamePaneByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::UndoRenamePane {
                    target: PaneTarget::Pane(pane_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::TogglePanePinnedByPaneId { pane_id } => {
            senders
                .send_to_screen(ScreenInstruction::TogglePanePinned {
                    target: PaneTarget::Pane(pane_id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        // Tab-targeting CLI-only variants
        Action::UndoRenameTabByTabId { id } => {
            senders
                .send_to_screen(ScreenInstruction::UndoRenameTab {
                    tab: TabTarget::Id(id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ToggleActiveSyncTabByTabId { id } => {
            senders
                .send_to_screen(ScreenInstruction::ToggleActiveSyncTab {
                    tab: TabTarget::Id(id),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::ToggleFloatingPanesByTabId { id } => {
            senders
                .send_to_screen(ScreenInstruction::ToggleFloatingPanes {
                    tab: TabTarget::Id(id),
                    default_shell: default_shell.clone(),
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::PreviousSwapLayoutByTabId { id } => {
            senders
                .send_to_screen(ScreenInstruction::SwapLayout {
                    tab: TabTarget::Id(id),
                    direction: SwapDirection::Previous,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::NextSwapLayoutByTabId { id } => {
            senders
                .send_to_screen(ScreenInstruction::SwapLayout {
                    tab: TabTarget::Id(id),
                    direction: SwapDirection::Next,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
        Action::MoveTabByTabId { id, direction } => {
            senders
                .send_to_screen(ScreenInstruction::MoveTab {
                    tab: TabTarget::Id(id),
                    direction,
                    completion: Some(NotificationEnd::new(completion_tx)),
                })
                .with_context(err_context)?;
        },
    }
    Ok(should_break)
}

#[cfg(test)]
#[path = "unit/pane_completion_tests.rs"]
mod pane_completion_tests;

#[cfg(test)]
#[path = "unit/configuration_completion_tests.rs"]
mod configuration_completion_tests;

#[cfg(test)]
#[path = "unit/input_barrier_tests.rs"]
mod input_barrier_tests;

#[cfg(test)]
#[path = "unit/notification_tests.rs"]
mod notification_tests;

#[cfg(test)]
#[path = "unit/routing_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/quit_tests.rs"]
mod quit_tests;
