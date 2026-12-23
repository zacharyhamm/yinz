//! Correlated requests to session services, with no stdin loop or mutation retries.
use crate::session_target::SessionEndpoint;
use std::time::{Duration, Instant};
use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, ServerToClientMsg};
use yinz_runtime::errors::prelude::*;
use yinz_types::{input::actions::Action, internal_ids::SessionName};

pub fn request(
    session: &impl SessionEndpoint,
    action: Action,
    caller: Option<yinz_types::internal_ids::TerminalId>,
) -> Result<serde_json::Value> {
    pipe_request(session, action, caller, decode_reply)
}

pub fn raw_request(
    session: &impl SessionEndpoint,
    action: Action,
    caller: Option<yinz_types::internal_ids::TerminalId>,
) -> Result<serde_json::Value> {
    pipe_request(session, action, caller, |output| {
        let value: serde_json::Value =
            serde_json::from_str(output).context("invalid service reply")?;
        if let Some(error) = value.get("error") {
            return Err(anyhow!("{error}"));
        }
        Ok(value)
    })
}

fn pipe_request(
    session: &impl SessionEndpoint,
    action: Action,
    caller: Option<yinz_types::internal_ids::TerminalId>,
    decode: impl Fn(&str) -> Result<serde_json::Value>,
) -> Result<serde_json::Value> {
    let timeout = Duration::from_secs(30);
    let Action::CliPipe { ref pipe_id, .. } = action else {
        return Err(anyhow!("expected a service pipe request"));
    };
    let pipe_id = pipe_id.clone();
    exchange(
        session,
        timeout,
        ClientToServerMsg::Action {
            action,
            terminal_id: caller,
            client_id: None,
            is_cli_client: true,
        },
        |message| match message {
            ServerToClientMsg::CliPipeOutput { pipe_name, output } if pipe_name == pipe_id => {
                Some(decode(&output))
            },
            _ => None,
        },
    )
}

/// Call a plugin's named command with a CLI pipe and return the text it replies with. Every error
/// says whether the plugin failed, stopped, or may still have acted; nothing is retried.
pub fn plugin_call(
    session: &impl SessionEndpoint,
    action: Action,
    caller: Option<yinz_types::internal_ids::TerminalId>,
) -> Result<String> {
    plugin_call_at(
        &session.socket(),
        session.name(),
        Duration::from_secs(30),
        action,
        caller,
    )
}

fn plugin_call_at(
    path: &std::path::Path,
    session: &SessionName,
    timeout: Duration,
    action: Action,
    caller: Option<yinz_types::internal_ids::TerminalId>,
) -> Result<String> {
    let Action::CliPipe { ref pipe_id, .. } = action else {
        return Err(anyhow!("expected a plugin command call"));
    };
    let pipe_id = pipe_id.clone();
    exchange_at(
        path,
        session,
        timeout,
        ClientToServerMsg::Action {
            action,
            terminal_id: caller,
            client_id: None,
            is_cli_client: true,
        },
        |message| match message {
            ServerToClientMsg::CliPipeOutput { pipe_name, output } if pipe_name == pipe_id => {
                Some(Ok(output))
            },
            ServerToClientMsg::UnblockCliPipeInput { pipe_name } if pipe_name == pipe_id => {
                Some(Err(anyhow!("the command gave no reply")))
            },
            _ => None,
        },
    )
    .map_err(|error| match error.downcast_ref::<ExchangeError>() {
        // The plugin host labels every outcome of a delivered call.
        Some(ExchangeError::Server(text))
            if text.starts_with("failed: ") || text.starts_with("stopped: ") =>
        {
            error
        },
        // The provider was listed, but went away before the host could deliver the call.
        Some(ExchangeError::Server(text)) => {
            anyhow!("stopped: {text}; the outcome is unknown")
        },
        Some(ExchangeError::NoReply(_)) => anyhow!(
            "no reply within {} seconds; the outcome is unknown",
            timeout.as_secs_f32()
        ),
        Some(ExchangeError::Lost(_)) => {
            anyhow!("lost the connection to session {session}; the outcome is unknown")
        },
        None => error,
    })
}

/// Why a request that was sent has no usable reply.
#[derive(Debug)]
enum ExchangeError {
    /// The session reported an error for the request.
    Server(String),
    /// The deadline passed.
    NoReply(SessionName),
    /// The session exited, disconnected or sent something unreadable.
    Lost(String),
}

impl std::fmt::Display for ExchangeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Server(text) | Self::Lost(text) => formatter.write_str(text),
            Self::NoReply(session) => write!(formatter, "no reply from session {session} before the deadline; check required background plugins. The request was not retried; read the stored data before repeating a mutation"),
        }
    }
}
impl std::error::Error for ExchangeError {}

/// A server rejection, distinct from an unavailable connection or a timed-out reply.
#[derive(Debug)]
pub struct PluginRequestRejected(pub String);

impl std::fmt::Display for PluginRequestRejected {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}
impl std::error::Error for PluginRequestRejected {}

/// Plugin lifecycle commands run on the machine hosting the session, so this is always local.
pub fn plugin_request(
    session: &impl SessionEndpoint,
    request: yinz_types::cli::PluginRequest,
) -> Result<yinz_types::cli::PluginResponse> {
    plugin_request_at(
        &session.socket(),
        session.name(),
        Duration::from_secs(30),
        request,
    )
}

fn plugin_request_at(
    path: &std::path::Path,
    session: &SessionName,
    timeout: Duration,
    request: yinz_types::cli::PluginRequest,
) -> Result<yinz_types::cli::PluginResponse> {
    let keys = request.operation == yinz_types::cli::PluginOperation::Keys;
    let request_id = uuid::Uuid::new_v4().to_string();
    let value = exchange_at(
        path,
        session,
        timeout,
        ClientToServerMsg::PluginRequest {
            request_id: request_id.clone(),
            request,
        },
        |message| match message {
            ServerToClientMsg::PluginResponse {
                request_id: id,
                result,
            } if id == request_id => Some(
                result
                    .map_err(|error| anyhow::Error::new(PluginRequestRejected(error)))
                    .and_then(|response| {
                        serde_json::to_value(response).context("encode plugin response")
                    }),
            ),
            _ => None,
        },
    )
    .map_err(|error| match error.downcast_ref::<ExchangeError>() {
        // A server that predates the operation cannot decode it, and drops it without a reply.
        Some(ExchangeError::NoReply(_)) if keys => anyhow!(
            "no reply from session {session} within {} seconds; the session may be older than this command and may need an update",
            timeout.as_secs_f32()
        ),
        _ => error,
    })?;
    serde_json::from_value(value).context("decode plugin response")
}

pub fn data_request(
    session: &impl SessionEndpoint,
    request: yinz_types::cli::DataRequest,
) -> Result<serde_json::Value> {
    let request_id = uuid::Uuid::new_v4().to_string();
    exchange(
        session,
        Duration::from_secs(30),
        ClientToServerMsg::DataRequest {
            request_id: request_id.clone(),
            request,
        },
        |message| match message {
            ServerToClientMsg::DataResponse {
                request_id: id,
                result,
            } if id == request_id => Some(
                result
                    .map_err(anyhow::Error::msg)
                    .and_then(|json| serde_json::from_str(&json).context("invalid data reply")),
            ),
            _ => None,
        },
    )
}

pub(crate) fn exchange<T>(
    session: &impl SessionEndpoint,
    timeout: Duration,
    message: ClientToServerMsg,
    decode: impl FnMut(ServerToClientMsg) -> Option<Result<T>>,
) -> Result<T> {
    exchange_at(&session.socket(), session.name(), timeout, message, decode)
}

fn exchange_at<T>(
    path: &std::path::Path,
    session: &SessionName,
    timeout: Duration,
    message: ClientToServerMsg,
    mut decode: impl FnMut(ServerToClientMsg) -> Option<Result<T>>,
) -> Result<T> {
    let socket =
        crate::os_input_output::connect_with_deadline(path, timeout, Duration::from_millis(50))
            .context("cannot connect to selected session")?;
    let (mut sender, mut receiver) =
        crate::os_input_output_unix::setup_ipc(socket, path).context("cannot set up CLI IPC")?;
    let deadline = Instant::now() + timeout;
    sender
        .send_client_msg(message)
        .context("cannot send request; outcome may be unknown, read before retrying a mutation")?;
    let result = (|| loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(ExchangeError::NoReply(session.clone()).into());
        }
        receiver
            .set_recv_timeout(Some(remaining))
            .context("cannot bound service reply wait")?;
        match receiver.recv_server_msg() {
                IpcRecv::Msg(ServerToClientMsg::LogError { lines }, _) => return Err(ExchangeError::Server(lines.join("\n")).into()),
                IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => return Err(ExchangeError::Lost(format!("session exited before the service replied: {exit_reason:?}")).into()),
                IpcRecv::Idle => return Err(ExchangeError::NoReply(session.clone()).into()),
                IpcRecv::Eof => return Err(ExchangeError::Lost("session disconnected before the service replied; check the stored data before repeating a mutation".into()).into()),
                IpcRecv::Malformed => return Err(ExchangeError::Lost("invalid IPC reply from session".into()).into()),
                IpcRecv::Msg(message, _) => if let Some(result) = decode(message) { return result; },

            }
    })();
    sender
        .send_client_msg(ClientToServerMsg::ClientExited)
        .context("disconnecting CLI client")
        .non_fatal();
    result
}

fn decode_reply(output: &str) -> Result<serde_json::Value> {
    let reply: serde_json::Value = serde_json::from_str(output).context("invalid service reply")?;
    match reply.get("ok").and_then(serde_json::Value::as_bool) {
        Some(true) => reply
            .get("data")
            .cloned()
            .ok_or_else(|| anyhow!("service reply has no data")),
        Some(false) => Err(anyhow!(
            "{}",
            reply
                .get("error")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("service request failed")
        )),
        None => Err(anyhow!(
            "service reply has no success status; update the session's background plugin"
        )),
    }
}

#[cfg(test)]
#[path = "unit/store_client_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "unit/cli_transport.rs"]
mod transport_tests;
