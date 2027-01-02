//! Action completion waits and ordered reporting to CLI clients.
use std::time::Duration;
use tokio::sync::oneshot::{self, error::RecvError};
use yinz_bus::background_jobs::SessionCheckpointWriter;
use yinz_bus::global_async_runtime::get_tokio_runtime;
use yinz_bus::os_input_output::ClientTransport;
use yinz_bus::route::ActionCompletionResult;
use yinz_bus::ClientId;
use yinz_errors::prelude::*;
use yinz_ipc::ipc::{ExitReason, ServerToClientMsg, UNCONFIRMED_ACTION};
use yinz_types::input::actions::Action;

use crate::ActionCaller;

pub(super) const ACTION_COMPLETION_TIMEOUT: Duration = Duration::from_secs(1);

/// How long the CLI waits for a save. A save syncs several files and directories in turn, after
/// any background checkpoint, and one sync can take seconds on a busy disk.
pub(super) const CLI_SAVE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the CLI waits for an answer that can take more than a moment, and a macro for any
/// step: see [`cli_completion_timeout`].
pub(super) const CLI_QUERY_TIMEOUT: Duration = Duration::from_secs(30);
/// Plugins wait for less, to report the outcome before their own thirty-second call deadline.
pub const PLUGIN_SAVE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the CLI waits for `action`, unless it waits without a limit. It holds up nothing but
/// that command.
pub(super) fn cli_completion_timeout(action: &Action) -> Duration {
    match action {
        // Their answer is what the command prints. The PTY thread looks up the command of every
        // pane for the first two, and may run a discovery hook for each.
        Action::DumpLayout
        | Action::ListClients
        | Action::NewTab {
            first_pane_unblock_condition: None,
            ..
        }
        // These start the panes of a layout, as a new tab does.
        | Action::OverrideLayout { .. }
        | Action::GoToTabName { create: true, .. }
        // Loads a plugin, for which a CLI launch waits without a limit.
        | Action::StartOrReloadPlugin { .. }
        // Held by the notification policy until it decides or runs out of time.
        | Action::Notify(_) => CLI_QUERY_TIMEOUT,
        _ => ACTION_COMPLETION_TIMEOUT,
    }
}

/// Why a wait ended without a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unanswered {
    /// The sender was dropped, which some actions do on purpose.
    Dropped,
    TimedOut,
}

/// What a wait reports when the action owner never acknowledged completion.
fn unconfirmed() -> ActionCompletionResult {
    ActionCompletionResult {
        confirmed: false,
        switch_source_retained: false,
        agent_tab: None,
        exit_status: None,
        affected_pane_id: None,
        affected_tab_id: None,
        created_tab_id: None,
        error_message: None,
        stdout_message: None,
    }
}

/// Wait for a requested save. A save that was not acknowledged has an unknown outcome and
/// carries an error saying so, so that no requester can read it as saved. Pass the receiver by
/// reference to learn the outcome of such a save later.
pub fn wait_for_session_save(
    receiver: impl Future<Output = Result<ActionCompletionResult, RecvError>>,
    action_name: &str,
    timeout: Duration,
    checkpoint: &SessionCheckpointWriter,
) -> ActionCompletionResult {
    let mut result =
        wait_for_completion(receiver, action_name, Some(timeout)).unwrap_or_else(|_| unconfirmed());
    if !result.confirmed && result.error_message.is_none() {
        log::error!("Unconfirmed session save: {}", checkpoint.progress());
        result.error_message =
            Some("Session save was not confirmed in time; it may not have been saved".into());
    }
    result
}

pub fn wait_for_action_completion(
    receiver: oneshot::Receiver<ActionCompletionResult>,
    action_name: &str,
    wait_forever: bool,
) -> ActionCompletionResult {
    let timeout = (!wait_forever).then_some(ACTION_COMPLETION_TIMEOUT);
    wait_for_completion(receiver, action_name, timeout).unwrap_or_else(|_| unconfirmed())
}

/// Wait for a routed action. The CLI takes an answer without a result for success, so it is told
/// when the outcome is unknown, and so is a macro, whose next step builds on this one. Other
/// callers read `confirmed`.
pub(super) fn wait_for_routed_action(
    receiver: oneshot::Receiver<ActionCompletionResult>,
    action_name: &str,
    timeout: Option<Duration>,
    caller: ActionCaller,
) -> ActionCompletionResult {
    wait_for_completion(receiver, action_name, timeout).unwrap_or_else(|unanswered| {
        let mut result = unconfirmed();
        if unanswered == Unanswered::TimedOut
            && matches!(caller, ActionCaller::Cli | ActionCaller::Macro)
        {
            result.error_message = Some(format!("Action {action_name} {UNCONFIRMED_ACTION}"));
        }
        result
    })
}

fn wait_for_completion(
    receiver: impl Future<Output = Result<ActionCompletionResult, RecvError>>,
    action_name: &str,
    timeout: Option<Duration>,
) -> Result<ActionCompletionResult, Unanswered> {
    let runtime = get_tokio_runtime();
    let Some(timeout) = timeout else {
        return runtime.block_on(receiver).map_err(|e| {
            log::error!("Failed to wait for action {}: {}", action_name, e);
            Unanswered::Dropped
        });
    };
    match runtime.block_on(async { tokio::time::timeout(timeout, receiver).await }) {
        Ok(Ok(result)) => Ok(result),
        // The sender was dropped rather than signalled. That is not a
        // failure and emphatically not a timeout: an action that does its
        // own waiting — every warp does, on a budget of its own — drops the
        // completion channel on purpose, because the thing worth waiting
        // for is not the one this channel reports. Logging it as a timeout
        // put an `Action WarpTab did not complete within 1s timeout` on top
        // of every warp, successful ones included, directly over the signal
        // anyone debugging a warp is looking for.
        Ok(Err(_)) => Err(Unanswered::Dropped),
        Err(_) => {
            log::error!("Action {action_name} did not complete within {timeout:?} timeout");
            Err(Unanswered::TimedOut)
        },
    }
}

pub(super) fn report_action_completion(
    result: &mut ActionCompletionResult,
    action_name: &str,
    must_name_pane: bool,
    creates_group: bool,
    is_blocking_pane: bool,
    cli_client_id: Option<ClientId>,
    os_input: Option<&dyn ClientTransport>,
) {
    if must_name_pane && result.affected_pane_id.is_none() && result.error_message.is_none() {
        result.error_message = Some(format!("Action {action_name} completed without a pane ID"));
    }
    if let Some(error_message) = &result.error_message {
        send_error_to_client(cli_client_id, os_input, error_message);
    }
    // A group's first tab also produces tab/pane IDs; group commands return only the group ID.
    if creates_group {
        result.affected_tab_id = None;
        result.affected_pane_id = None;
    }
    // A CLI client stops at its first Log: include the headless plugin ID in that message.
    let mut pane_id_sent = false;
    if result.error_message.is_none()
        && let Some(stdout_message) = &result.stdout_message
    {
        let mut lines = vec![stdout_message.clone()];
        if let Some(pane_id) = result.affected_pane_id {
            lines.push(pane_id.to_string());
            pane_id_sent = true;
        }
        send_output_to_client(cli_client_id, os_input, lines);
    }
    // Return tab ID to CLI clients as plain text
    if let Some(tab_id) = result.affected_tab_id {
        send_output_to_client(cli_client_id, os_input, vec![tab_id.to_string()]);
    }
    // Return pane ID to CLI clients as plain text
    if !pane_id_sent && let Some(pane_id) = result.affected_pane_id {
        send_output_to_client(cli_client_id, os_input, vec![pane_id.to_string()]);
    }
    // A blocking pane's exit status, last: the client stops reading at `Exit`, so the ids above
    // have to be on the wire before it. Not sent alongside an error or a stdout message, which
    // already ended the client's wait. The client of a blocking pane reads until `Exit`, so it is
    // sent one without a status too, and never one that says the command succeeded. A blocking new
    // tab without a status is sent none: its client stops at the unblock that follows the ID.
    // Clients up to 0.1.3 read that answer only up to the ID. They would take the `Exit` for the
    // answer to the next tab of their layout, and stop there.
    let exit_reason = match result.exit_status {
        Some(exit_status) => Some(ExitReason::CustomExitStatus(exit_status)),
        None => is_blocking_pane.then(|| {
            ExitReason::Error(
                "The pane was closed or moved to another session, or a signal ended its command"
                    .into(),
            )
        }),
    };
    if result.error_message.is_none()
        && result.stdout_message.is_none()
        && let Some(exit_reason) = exit_reason
        && let Some(cli_client_id) = cli_client_id
        && let Some(os_input) = os_input
    {
        os_input
            .send_to_client(cli_client_id, ServerToClientMsg::Exit { exit_reason })
            .with_context(|| format!("sending action exit status to client {cli_client_id}"))
            .non_fatal();
    }
}

pub(super) fn send_error_to_client(
    cli_client_id: Option<ClientId>,
    os_input: Option<&dyn ClientTransport>,
    error_message: &str,
) {
    if let Some(cli_client_id) = cli_client_id
        && let Some(os_input) = os_input
    {
        os_input
            .send_to_client(
                cli_client_id,
                ServerToClientMsg::LogError {
                    lines: vec![error_message.to_string()],
                },
            )
            .with_context(|| format!("sending action error to client {cli_client_id}"))
            .non_fatal();
    }
}

pub(super) fn send_output_to_client(
    cli_client_id: Option<ClientId>,
    os_input: Option<&dyn ClientTransport>,
    output_lines: Vec<String>,
) {
    if let Some(cli_client_id) = cli_client_id
        && let Some(os_input) = os_input
    {
        os_input
            .send_to_client(
                cli_client_id,
                ServerToClientMsg::Log {
                    lines: output_lines,
                },
            )
            .with_context(|| format!("sending action output to client {cli_client_id}"))
            .non_fatal();
    }
}

pub(super) fn send_adoption_error_to_client(
    client: Option<ClientId>,
    os_input: Option<&dyn ClientTransport>,
    error: anyError,
) {
    if let Some(failure) = error.downcast_ref::<yinz_types::data::WarpAdoptionFailure>()
        && !failure.replay.is_empty()
        && let (Some(client), Some(os_input)) = (client, os_input)
    {
        let mut failure = failure.clone();
        failure.message = format!("{error:#}");
        os_input
            .send_to_client(client, ServerToClientMsg::WarpAdoptionFailed(failure))
            .context("return buffered output after failed adoption")
            .non_fatal();
    } else {
        send_error_to_client(client, os_input, &format!("{error:#}"));
    }
}
