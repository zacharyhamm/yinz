//! The native terminal socket: one browser's live view of one agent's terminal.
//!
//! Browsers cannot set headers on a WebSocket, so the upgrade carries no credentials.
//! It is admitted on Origin alone, and its first message must present the bearer token
//! within [`FIRST_MESSAGE_TIMEOUT`], or half the listener's idle timeout if that is
//! shorter. The web plugin then admits the stream by answering
//! its `POST /api/agent/term/stream` route for the same agent. After that, output goes
//! straight from the owning screen through [`crate::Backend::open_terminal`], without a
//! plugin round trip or per-message authentication.
//!
//! A single `output=binary-v1` query parameter selects binary output frames.
//! The hello, input and error messages are always JSON text.
//!
//! Input takes the same path only when the plugin's answer grants it with
//! `"input": true`. Admitting a read does not admit writes: a plugin may refuse
//! `/api/agent/term/input` while it still serves output. Without that grant the socket
//! refuses input, and the client writes through the plugin's input route instead.
//!
//! The upgraded connection keeps its listener permit, generation and lifetime, so a
//! socket closes with 1001 at the connection limit and the client resumes from its
//! cursor on a new one.
use crate::{
    auth::{limiter::Bucket, AuthError, SessionInfo},
    policy, request,
    service::{self, Body, State},
    TerminalSession,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::Bytes;
use futures_util::{
    stream::{SplitSink, SplitStream},
    SinkExt, StreamExt,
};
use http::{header::HeaderMap, HeaderValue, Response, StatusCode};
use hyper::upgrade::{OnUpgrade, Upgraded};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use tokio_tungstenite::{
    tungstenite::{
        handshake::derive_accept_key,
        protocol::{frame::coding::CloseCode, CloseFrame, Role, WebSocketConfig},
        Message,
    },
    WebSocketStream,
};
use tokio_util::sync::CancellationToken;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    agent::control::{AgentOutcome, AgentResponse, TerminalFrame, WebTerminalInput},
    web::{WebAuth, WebMethod, WebReply, WebRequest},
};
use zeroize::Zeroizing;

/// The socket's upgrade path. A GET with WebSocket upgrade headers.
pub(crate) const PATH: &str = "/api/agent/term/socket";
/// The plugin route whose answer admits a stream.
const GATE: &str = "/api/agent/term/stream";
const FIRST_MESSAGE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the owning screen holds a read with no new output.
const READ_WAIT_MS: u32 = 15_000;
/// How often an open socket re-checks its session and the update state.
const VALIDITY_INTERVAL: Duration = Duration::from_secs(5);
/// Matches the largest API request body; input batches are at most 32 KiB of base64.
const MAX_MESSAGE: usize = 64 * 1024;
const MAX_BINARY_HEADER: usize = 1024;
const MAX_BINARY_MESSAGE: usize = 4 * 1024 * 1024;
const PER_SESSION: usize = 4;
const TOTAL: usize = 16;
/// Input messages per second for one socket. Typing, repeats and mouse motion fit.
const INPUT_RATE: u32 = 100;
const INPUT_BURST: u32 = 200;
/// Input waiting for the owning screen before the socket refuses more.
const INPUT_BACKLOG: usize = 64;
/// A pane mid-escape cannot snapshot yet. Retry shortly.
const NO_FRAME_RETRY: Duration = Duration::from_millis(50);
/// An empty read that returns this early was not held: the owning screen answers at once
/// when its parked reads are at their limit. Retry at the polling client's pace instead.
const UNHELD_READ: Duration = Duration::from_millis(READ_WAIT_MS as u64 / 2);
const UNHELD_RETRY: Duration = Duration::from_millis(250);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// Ping periods without any message from the peer, pongs included, before the socket
/// treats the peer as gone.
const PEER_TIMEOUT_PINGS: u32 = 6;

/// Close codes the client maps to its states. 1001 resumes; 1013 retries later.
mod code {
    pub const NORMAL: u16 = 1000;
    pub const GOING_AWAY: u16 = 1001;
    pub const TRY_AGAIN: u16 = 1013;
    pub const INVALID: u16 = 4400;
    pub const UNAUTHENTICATED: u16 = 4401;
    pub const REFUSED: u16 = 4403;
    pub const TARGET_CHANGED: u16 = 4409;
    pub const RATE_LIMITED: u16 = 4429;
    pub const FAILED: u16 = 4500;
}

/// The connection task's slot for an upgraded request's socket loop.
pub(crate) type Slot = Arc<std::sync::Mutex<Option<tokio::sync::oneshot::Sender<Job>>>>;

/// Open sockets per web session, bounded per session and in total.
#[derive(Default)]
pub(crate) struct Registry(std::sync::Mutex<HashMap<String, usize>>);

struct Registration {
    state: Arc<State>,
    id: String,
}

impl Registration {
    fn new(state: &Arc<State>, id: &str) -> Option<Self> {
        let mut open = state
            .terminal_sockets
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if open.values().sum::<usize>() >= TOTAL
            || open.get(id).copied().unwrap_or(0) >= PER_SESSION
        {
            return None;
        }
        *open.entry(id.to_owned()).or_default() += 1;
        Some(Self {
            state: state.clone(),
            id: id.to_owned(),
        })
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut open = self
            .state
            .terminal_sockets
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(count) = open.get_mut(&self.id) {
            *count -= 1;
            if *count == 0 {
                open.remove(&self.id);
            }
        }
    }
}

/// An accepted upgrade, run by the connection task once Hyper releases the connection.
pub(crate) struct Job {
    upgrade: OnUpgrade,
    state: Arc<State>,
    output: Output,
}

fn has_token(headers: &HeaderMap, name: &str, token: &str) -> bool {
    headers.get_all(name).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value
                .split(',')
                .any(|t| t.trim().eq_ignore_ascii_case(token))
        })
    })
}

/// The `Sec-WebSocket-Accept` value for a valid version 13 upgrade request.
fn accept_key(headers: &HeaderMap) -> Option<String> {
    if !has_token(headers, "connection", "upgrade") || !has_token(headers, "upgrade", "websocket") {
        return None;
    }
    if policy::single(headers, "sec-websocket-version").ok()?? != "13" {
        return None;
    }
    let key = policy::single(headers, "sec-websocket-key").ok()??;
    (STANDARD.decode(key).ok()?.len() == 16).then(|| derive_accept_key(key.as_bytes()))
}

/// Answers the upgrade GET. Credentials arrive in the first message, so this checks
/// only the request's origin and form before handing the connection to its task.
pub(crate) fn upgrade(
    parts: &mut http::request::Parts,
    peer: SocketAddr,
    state: &Arc<State>,
    slot: &Slot,
    output: Output,
) -> (Response<Body>, bool) {
    if let Err(status) = policy::same_origin(&parts.headers, peer, &state.settings) {
        return (service::error(status, "request_rejected"), true);
    }
    let Some(accept) = accept_key(&parts.headers) else {
        let mut response = service::error(StatusCode::UPGRADE_REQUIRED, "websocket_required");
        response
            .headers_mut()
            .insert("upgrade", HeaderValue::from_static("websocket"));
        response
            .headers_mut()
            .insert("sec-websocket-version", HeaderValue::from_static("13"));
        return (response, true);
    };
    let Some(upgrade) = parts.extensions.remove::<OnUpgrade>() else {
        return (
            service::error(StatusCode::BAD_REQUEST, "websocket_required"),
            true,
        );
    };
    let job = Job {
        upgrade,
        state: state.clone(),
        output,
    };
    let sent = slot
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .is_some_and(|sender| sender.send(job).is_ok());
    if !sent {
        return (
            service::error(StatusCode::BAD_REQUEST, "websocket_required"),
            true,
        );
    }
    let mut response = Response::new(Body::new(Bytes::new()));
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert("upgrade", HeaderValue::from_static("websocket"));
    headers.insert("connection", HeaderValue::from_static("Upgrade"));
    if let Ok(accept) = HeaderValue::from_str(&accept) {
        headers.insert("sec-websocket-accept", accept);
    }
    (response, false)
}

type Socket = WebSocketStream<TokioIo<Upgraded>>;

struct Close {
    code: u16,
    reason: &'static str,
}

const fn close(code: u16, reason: &'static str) -> Close {
    Close { code, reason }
}

/// How a socket ends: a close frame to send, or a peer that is already gone or has
/// stopped reading.
enum End {
    Close(Close),
    Gone,
}

impl From<Close> for End {
    fn from(close: Close) -> Self {
        End::Close(close)
    }
}

impl Job {
    /// Runs the socket until it ends or `stop` asks it to close with 1001.
    pub(crate) async fn run(self, stop: CancellationToken) {
        let upgraded = match self.upgrade.await {
            Ok(upgraded) => upgraded,
            Err(error) => {
                Err::<(), _>(error)
                    .context("take over an upgraded terminal socket")
                    .non_fatal();
                return;
            },
        };
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let socket: Socket =
            WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(config))
                .await;
        let (socket, mut stream) = socket.split();
        let mut sink = Sink {
            socket,
            patience: peer_timeout(&self.state),
            output: self.output,
        };
        // Outlives `serve`, which `stop` drops mid-flight. See below.
        let mut intake = None;
        let end = tokio::select! {
            biased;
            _ = stop.cancelled() => End::Close(close(code::GOING_AWAY, "connection lifetime")),
            end = serve(&self.state, &mut sink, &mut stream, &mut intake) => end,
        };
        if let End::Close(Close {
            code: status,
            reason,
        }) = end
        {
            // The client resumes after a 1001 without sending anything again, so input it
            // sent before it saw that close is written here or lost. After any other close
            // the client has stopped its own input, or the socket has refused it.
            let mut late = intake.as_mut().filter(|_| status == code::GOING_AWAY);
            let frame = CloseFrame {
                code: CloseCode::from(status),
                reason: reason.into(),
            };
            let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
                let _ = sink.send(Message::Close(Some(frame))).await;
                // Wait briefly for the peer's close so the TCP close is orderly.
                while let Some(Ok(message)) = stream.next().await {
                    match message {
                        Message::Close(_) => break,
                        // The close frame is out, so a refusal cannot be reported. Take
                        // nothing after it, as a refusal ends an open socket.
                        Message::Text(text) => {
                            let refused = late
                                .as_mut()
                                .is_some_and(|intake| intake.accept(text.as_str()).is_err());
                            if refused {
                                late = None;
                            }
                        },
                        _ => {},
                    }
                }
            })
            .await;
        }
    }
}

type Stream = SplitStream<Socket>;

/// The socket's sending half. A peer that has not taken a message for as long as the
/// socket waits to hear from it has stopped reading. Without that bound a blocked send
/// would hold the socket's loop, and with it the pings, the peer timeout and the session
/// checks, until the connection's lifetime ends.
struct Sink {
    socket: SplitSink<Socket, Message>,
    patience: Duration,
    output: Output,
}

/// The peer is gone, or has stopped reading.
struct Unsent;

impl Sink {
    async fn send_frame(&mut self, frame: &TerminalFrame, input: Option<bool>) -> Result<(), End> {
        match self.output.encode(frame, input) {
            Ok(message) => self.send(message).await.map_err(|_| End::Gone),
            Err(error) => {
                Err::<(), _>(error)
                    .context("encode terminal frame")
                    .non_fatal();
                let mut response = AgentResponse::new(AgentOutcome::Failed);
                response.message = Some("Terminal frame is too large".into());
                Err(fail(self, &response, "read").await)
            },
        }
    }

    async fn send(&mut self, message: Message) -> Result<(), Unsent> {
        match tokio::time::timeout(self.patience, self.socket.send(message)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) | Err(_) => Err(Unsent),
        }
    }
}

/// How often the socket pings. Any traffic resets the listener's idle timer, so pings
/// keep a quiet socket open.
fn ping_period(state: &State) -> Duration {
    (state.settings.header_timeout / 2).max(Duration::from_millis(100))
}

/// How long the socket waits on a peer, to hear anything from it or to have it take a
/// message, before treating it as gone.
fn peer_timeout(state: &State) -> Duration {
    ping_period(state) * PEER_TIMEOUT_PINGS
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    token: String,
    agent: serde_json::Value,
    #[serde(default)]
    after: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum ClientMessage {
    Input { data: WebTerminalInput },
}

async fn next_text(stream: &mut Stream) -> Result<String, End> {
    loop {
        match stream.next().await {
            Some(Ok(Message::Text(text))) => return Ok(text.as_str().to_owned()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(Message::Close(_))) => return Err(close(code::NORMAL, "closed").into()),
            Some(Ok(_)) => return Err(close(code::INVALID, "expected text").into()),
            Some(Err(_)) | None => return Err(End::Gone),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Output {
    Text,
    BinaryV1,
}

#[derive(Serialize)]
#[serde(tag = "type", rename = "frame")]
struct Envelope<T> {
    terminal: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<bool>,
}

#[derive(Serialize)]
struct Metadata<'a> {
    cols: usize,
    rows: usize,
    cursor: &'a str,
    snapshot: bool,
    snapshot_continues: bool,
    supports_kitty_keyboard_protocol: bool,
}

impl Output {
    pub(crate) fn from_query(query: &[(String, String)]) -> Self {
        let mut hints = query
            .iter()
            .filter(|(key, _)| key == "output")
            .map(|(_, value)| value.as_str());
        match (hints.next(), hints.next()) {
            (Some("binary-v1"), None) => Self::BinaryV1,
            _ => Self::Text,
        }
    }

    /// Only the plugin's admission frame carries the input grant.
    fn encode(self, frame: &TerminalFrame, input: Option<bool>) -> Result<Message> {
        if self == Self::Text {
            let text = serde_json::to_string(&Envelope {
                terminal: frame,
                input,
            })
            .context("serialize terminal frame")?;
            return Ok(Message::Text(text.into()));
        }

        // Bound even escaped cursor text by the space left after the prefix and payload.
        const PREFIX: usize = size_of::<u32>();
        let budget = (MAX_BINARY_MESSAGE - PREFIX)
            .checked_sub(frame.data.len())
            .context("terminal output exceeds binary message limit")?
            .min(MAX_BINARY_HEADER);
        let terminal = Metadata {
            cols: frame.cols,
            rows: frame.rows,
            cursor: &frame.cursor,
            snapshot: frame.snapshot,
            snapshot_continues: frame.snapshot_continues,
            supports_kitty_keyboard_protocol: frame.supports_kitty_keyboard_protocol,
        };
        let mut header = [0; MAX_BINARY_HEADER];
        let mut remaining = &mut header[..budget];
        serde_json::to_writer(&mut remaining, &Envelope { terminal, input })
            .context("serialize bounded terminal header")?;
        let len = budget - remaining.len();
        let mut message = Vec::with_capacity(PREFIX + len + frame.data.len());
        message.extend_from_slice(&(len as u32).to_be_bytes());
        message.extend_from_slice(&header[..len]);
        message.extend_from_slice(&frame.data);
        Ok(Message::Binary(message.into()))
    }
}

/// Sends a failed `read` or `input` as the polling client would show it. False when the
/// peer is gone.
async fn report(sink: &mut Sink, response: &AgentResponse, source: &'static str) -> bool {
    let message = serde_json::json!({
        "type": "error",
        "source": source,
        "outcome": response.outcome,
        "message": response.message,
    });
    sink.send(Message::Text(message.to_string().into()))
        .await
        .is_ok()
}

/// Reports a failed `read` or `input` before closing.
async fn fail(sink: &mut Sink, response: &AgentResponse, source: &'static str) -> End {
    if !report(sink, response, source).await {
        return End::Gone;
    }
    match response.outcome {
        AgentOutcome::TargetChanged => close(code::TARGET_CHANGED, "target changed"),
        _ => close(code::FAILED, "terminal unavailable"),
    }
    .into()
}

/// Refuses an input message before closing with `close`. Reporting it as a failed write
/// stops the client's input with a warning, as a refused polling write does, instead of
/// losing that input, and whatever the client sent after it, without a word.
async fn refuse_input(sink: &mut Sink, message: &'static str, close: Close) -> End {
    let mut response = AgentResponse::new(AgentOutcome::Rejected);
    response.message = Some(message.into());
    if !report(sink, &response, "input").await {
        return End::Gone;
    }
    close.into()
}

async fn serve(
    state: &Arc<State>,
    sink: &mut Sink,
    stream: &mut Stream,
    late: &mut Option<Intake>,
) -> End {
    // The listener drops a connection idle for its header timeout. Expire first, so the
    // client learns why instead of seeing the connection reset.
    let first_message = FIRST_MESSAGE_TIMEOUT.min(state.settings.header_timeout / 2);
    let hello = match tokio::time::timeout(first_message, next_text(stream)).await {
        // A late first message says nothing about its credentials. 4401 would make the
        // client discard its session, so ask it to retry instead.
        Err(_) => return close(code::TRY_AGAIN, "authentication timeout").into(),
        Ok(Err(end)) => return end,
        // This copy is zeroized on every path, including a message that fails to parse.
        // The frame buffer it was read from belongs to the WebSocket and is not cleared.
        Ok(Ok(text)) => Zeroizing::new(text),
    };
    let Ok(Hello {
        token,
        agent,
        after,
    }) = serde_json::from_str::<Hello>(hello.as_str())
    else {
        return close(code::INVALID, "invalid first message").into();
    };
    drop(hello);
    let token = Zeroizing::new(token);
    let session = match authenticate(state, token).await {
        Ok(session) => session,
        Err(close) => return close.into(),
    };
    let Some(_registration) = Registration::new(state, &session.id) else {
        return close(code::RATE_LIMITED, "too many terminal sockets").into();
    };
    let admission = match admit(state, &session, &agent, after).await {
        Ok(admission) => admission,
        Err(response) => return fail_or_close(sink, response).await,
    };
    let backend = state.backend.clone();
    let terminal: Arc<dyn TerminalSession> =
        match tokio::task::spawn_blocking(move || backend.open_terminal(agent)).await {
            Ok(Ok(terminal)) => Arc::from(terminal),
            Ok(Err(refusal)) if refusal.code == "target_changed" => {
                return close(code::TARGET_CHANGED, "target changed").into()
            },
            // A live agent snapshot that timed out is transient, not a refusal: 4403
            // would keep the client polling for the rest of the view.
            Ok(Err(refusal)) if refusal.code == "unavailable" => {
                return close(code::TRY_AGAIN, "terminal unavailable").into()
            },
            Ok(Err(_)) => return close(code::REFUSED, "terminal refused").into(),
            Err(error) => {
                Err::<(), _>(error)
                    .context("open a native web terminal")
                    .non_fatal();
                return close(code::FAILED, "terminal unavailable").into();
            },
        };
    if let Err(end) = sink
        .send_frame(&admission.frame, Some(admission.input))
        .await
    {
        return end;
    }
    relay(state, &session, terminal, admission, sink, stream, late).await
}

async fn authenticate(state: &Arc<State>, token: Zeroizing<String>) -> Result<SessionInfo, Close> {
    let auth = state.auth.clone();
    let session =
        match service::file_work(state, move || auth.authenticate(Some(token.as_str()))).await {
            Ok(Ok(session)) => session,
            Ok(Err(AuthError::Unauthenticated)) => {
                return Err(close(code::UNAUTHENTICATED, "unauthenticated"))
            },
            Ok(Err(_)) | Err(_) => return Err(close(code::TRY_AGAIN, "sessions unavailable")),
        };
    // The session's API budget refills within a second or two; 4429 would keep the
    // client polling, which spends more of it.
    if state.auth.touch(&session).is_err() {
        return Err(close(code::TRY_AGAIN, "rate limited"));
    }
    Ok(session)
}

/// Why admission failed: a close code, or the owning screen's refusal to report first.
enum Refusal {
    Close(Close),
    Response(AgentResponse),
}

async fn fail_or_close(sink: &mut Sink, refusal: Refusal) -> End {
    match refusal {
        Refusal::Close(close) => close.into(),
        Refusal::Response(response) => fail(sink, &response, "read").await,
    }
}

/// The plugin's admission: the stream's first frame, and whether it granted input.
struct Admission {
    frame: TerminalFrame,
    input: bool,
}

/// Asks the web plugin to admit the stream by dispatching its gate route as this
/// session. A successful answer carries the stream's first frame. Input is granted only
/// by an explicit `"input": true`, so an answer that predates the field, or a plugin
/// that refuses its input route, keeps input on that route.
async fn admit(
    state: &Arc<State>,
    session: &SessionInfo,
    agent: &serde_json::Value,
    after: Option<String>,
) -> Result<Admission, Refusal> {
    if state.backend.quiesced() {
        return Err(Refusal::Close(close(code::TRY_AGAIN, "updating")));
    }
    let Ok(path) = request::normalize(GATE, None) else {
        return Err(Refusal::Close(close(code::FAILED, "invalid gate")));
    };
    let timeout = state.settings.post_timeout;
    let request = WebRequest {
        id: state
            .request_id
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        method: WebMethod::Post,
        path: path.path,
        segments: path.segments,
        query: vec![],
        headers: vec![("content-type".into(), "application/json".into())],
        body: Some(
            match after {
                Some(after) => serde_json::json!({"agent": agent, "after": after}),
                None => serde_json::json!({"agent": agent}),
            }
            .to_string(),
        ),
        auth: WebAuth {
            session: session.id.clone(),
            label: session.label.clone(),
        },
        deadline_ms: state
            .auth
            .now_ms()
            .saturating_add(timeout.as_millis() as i64),
    };
    let reply = match tokio::time::timeout(timeout, state.backend.dispatch(request)).await {
        Ok(Some(WebReply::Response(reply))) => reply,
        Ok(Some(WebReply::Unavailable { .. }) | None) | Err(_) => {
            return Err(Refusal::Close(close(code::TRY_AGAIN, "unavailable")))
        },
        Ok(Some(WebReply::Failed(_))) => {
            return Err(Refusal::Close(close(code::FAILED, "plugin failed")))
        },
    };
    match reply.status {
        200 => {},
        409 => {
            return Err(Refusal::Close(close(
                code::TARGET_CHANGED,
                "target changed",
            )))
        },
        503 => return Err(Refusal::Close(close(code::TRY_AGAIN, "unavailable"))),
        _ => return Err(Refusal::Close(close(code::REFUSED, "stream refused"))),
    }
    #[derive(Deserialize)]
    struct Answer {
        response: AgentResponse,
        #[serde(default)]
        input: Option<serde_json::Value>,
    }
    let Ok(Answer {
        mut response,
        input,
    }) = serde_json::from_str::<Answer>(&reply.body)
    else {
        return Err(Refusal::Close(close(code::REFUSED, "stream refused")));
    };
    let input = input == Some(serde_json::Value::Bool(true));
    match (&response.outcome, response.terminal.take()) {
        (AgentOutcome::Ok, Some(frame)) => Ok(Admission { frame, input }),
        // Mid-escape: the pane cannot snapshot yet; the client retries.
        (AgentOutcome::Ok, None) => Err(Refusal::Close(close(code::TRY_AGAIN, "terminal busy"))),
        _ => Err(Refusal::Response(response)),
    }
}

/// Whether the client needs the read after `frame` even when it is empty. After a
/// snapshot and its parts, the client withholds input until it has followed the
/// capture cursor to live output, so that read must neither wait nor be dropped.
fn settles(frame: &TerminalFrame, continued: bool) -> bool {
    frame.snapshot || frame.snapshot_continues || continued
}

/// Reads frames after admission until the owning screen refuses or the receiver goes
/// away. Timed-out reads with no output are not forwarded, except to settle a snapshot.
async fn read_frames(
    terminal: Arc<dyn TerminalSession>,
    mut after: String,
    mut continued: bool,
    frames: mpsc::Sender<AgentResponse>,
) {
    // Admission can be the final part of a snapshot started on a previous socket.
    // Always settle it, even when neither snapshot flag is set.
    let mut settle = true;
    loop {
        let reader = terminal.clone();
        let cursor = after.clone();
        let wait_ms = if settle { 1 } else { READ_WAIT_MS };
        let started = tokio::time::Instant::now();
        let response =
            match tokio::task::spawn_blocking(move || reader.read(Some(cursor), wait_ms)).await {
                Ok(response) => response,
                Err(error) => {
                    Err::<(), _>(error)
                        .context("read a native web terminal")
                        .non_fatal();
                    let mut response = AgentResponse::new(AgentOutcome::Failed);
                    response.message = Some("terminal reader stopped".into());
                    let _ = frames.send(response).await;
                    return;
                },
            };
        match (&response.outcome, &response.terminal) {
            (AgentOutcome::Ok, Some(frame))
                if !settle && !frame.snapshot && frame.data.is_empty() =>
            {
                after.clone_from(&frame.cursor);
                if started.elapsed() < UNHELD_READ {
                    tokio::time::sleep(UNHELD_RETRY).await;
                }
            },
            (AgentOutcome::Ok, Some(frame)) => {
                after.clone_from(&frame.cursor);
                settle = settles(frame, continued);
                continued = frame.snapshot_continues;
                if frames.send(response).await.is_err() {
                    return;
                }
            },
            (AgentOutcome::Ok, None) => tokio::time::sleep(NO_FRAME_RETRY).await,
            _ => {
                let _ = frames.send(response).await;
                return;
            },
        }
    }
}

/// Writes input in arrival order, one screen request at a time, and reports the first
/// failure. Later input is dropped after a failure, as the polling client stops.
///
/// The socket does not abort the writer when it ends. Its end drops the sender, which
/// its [`Intake`] holds, so the writer finishes the input it already accepted and then
/// stops: a resumable close, such as the connection's lifetime, does not lose typing
/// the client has already sent.
/// `halt` drops what remains once the session has ended, and a live update refuses it.
async fn write_input(
    terminal: Arc<dyn TerminalSession>,
    mut input: mpsc::Receiver<WebTerminalInput>,
    failures: mpsc::Sender<AgentResponse>,
    halt: CancellationToken,
    backend: Arc<dyn crate::Backend>,
) {
    while let Some(data) = input.recv().await {
        if halt.is_cancelled() {
            return;
        }
        if backend.quiesced() {
            let mut response = AgentResponse::new(AgentOutcome::Rejected);
            response.message = Some("The session is updating".into());
            let _ = failures.send(response).await;
            return;
        }
        let writer = terminal.clone();
        let response = tokio::task::spawn_blocking(move || writer.input(data))
            .await
            .unwrap_or_else(|error| {
                Err::<(), _>(error)
                    .context("write a native web terminal")
                    .non_fatal();
                AgentResponse::new(AgentOutcome::Failed)
            });
        if response.outcome != AgentOutcome::Ok {
            let _ = failures.send(response).await;
            return;
        }
    }
}

/// A socket's input side: what admits one message to the writer. It outlives the relay
/// loop, so [`Job::run`] can still take input that crossed a 1001 close on the wire.
struct Intake {
    state: Arc<State>,
    /// Whether the plugin granted streamed input.
    granted: bool,
    bucket: Bucket,
    writer: mpsc::Sender<WebTerminalInput>,
    halt: CancellationToken,
}

/// Why [`Intake::accept`] did not queue a message.
enum Refused {
    /// The failed write to report, and the close that follows it.
    Report(&'static str, Close),
    /// The writer stopped at a failed write, which its own report describes.
    WriterStopped,
}

impl Intake {
    fn accept(&mut self, text: &str) -> Result<(), Refused> {
        let Ok(ClientMessage::Input { data }) = serde_json::from_str(text) else {
            let closing = close(code::INVALID, "invalid message");
            return Err(Refused::Report("Invalid terminal socket message", closing));
        };
        // The plugin admitted output only. Its input route decides each write.
        if !self.granted {
            let closing = close(code::REFUSED, "input refused");
            return Err(Refused::Report(
                "This terminal does not take input over its stream",
                closing,
            ));
        }
        if let Err(message) = data.validate() {
            return Err(Refused::Report(
                message,
                close(code::INVALID, "invalid input"),
            ));
        }
        if self.bucket.spend(self.state.auth.now_ms()).is_err() {
            let closing = close(code::RATE_LIMITED, "input rate limited");
            return Err(Refused::Report("Terminal input exceeded its rate", closing));
        }
        // The polling route refuses writes during a live update; so does the socket,
        // for each message rather than at its next validity check.
        if self.state.backend.quiesced() {
            self.halt.cancel();
            let closing = close(code::TRY_AGAIN, "updating");
            return Err(Refused::Report("The session is updating", closing));
        }
        match self.writer.try_send(data) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                let closing = close(code::RATE_LIMITED, "input rate limited");
                Err(Refused::Report(
                    "Terminal input is arriving faster than the terminal accepts it",
                    closing,
                ))
            },
            Err(mpsc::error::TrySendError::Closed(_)) => Err(Refused::WriterStopped),
        }
    }
}

/// Aborts the socket's reader task when the socket ends. See [`write_input`] for why
/// the writer is left to finish.
struct Reader(tokio::task::JoinHandle<()>);
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn relay(
    state: &Arc<State>,
    session: &SessionInfo,
    terminal: Arc<dyn TerminalSession>,
    admission: Admission,
    sink: &mut Sink,
    stream: &mut Stream,
    late: &mut Option<Intake>,
) -> End {
    // Only the cursor and continuation flag are needed after sending admission.
    drop(admission.frame.data);
    // One frame in flight: the next read starts after the previous frame is sent, so a
    // slow browser holds output in the pane's log, where an overrun becomes a snapshot.
    let (frames_tx, mut frames) = mpsc::channel(1);
    let (input, input_rx) = mpsc::channel(INPUT_BACKLOG);
    let (failures_tx, mut failures) = mpsc::channel(1);
    let halt = CancellationToken::new();
    let _reader = Reader(tokio::spawn(read_frames(
        terminal.clone(),
        admission.frame.cursor,
        admission.frame.snapshot_continues,
        frames_tx,
    )));
    tokio::spawn(write_input(
        terminal,
        input_rx,
        failures_tx,
        halt.clone(),
        state.backend.clone(),
    ));
    let ping_period = ping_period(state);
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + ping_period, ping_period);
    // The pings are writes, so they refresh the listener's idle timer themselves. A peer
    // that sent nothing back, not even a pong, for this long has vanished: release its
    // place.
    let peer_timeout = peer_timeout(state);
    let mut heard = tokio::time::Instant::now();
    let mut validity = tokio::time::interval_at(
        tokio::time::Instant::now() + VALIDITY_INTERVAL,
        VALIDITY_INTERVAL,
    );
    let intake = late.insert(Intake {
        state: state.clone(),
        granted: admission.input,
        bucket: Bucket::new(state.auth.now_ms(), INPUT_RATE, INPUT_BURST),
        writer: input,
        halt: halt.clone(),
    });
    loop {
        tokio::select! {
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    heard = tokio::time::Instant::now();
                    match intake.accept(text.as_str()) {
                        Ok(()) => {},
                        Err(Refused::Report(message, closing)) => {
                            return refuse_input(sink, message, closing).await;
                        },
                        // Report that failure, which says what happened to the input,
                        // rather than a rate limit.
                        Err(Refused::WriterStopped) => {
                            return match failures.recv().await {
                                Some(response) => fail(sink, &response, "input").await,
                                None => close(code::FAILED, "terminal unavailable").into(),
                            };
                        },
                    }
                },
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => heard = tokio::time::Instant::now(),
                Some(Ok(Message::Close(_))) => return close(code::NORMAL, "closed").into(),
                Some(Ok(_)) => return close(code::INVALID, "expected text").into(),
                Some(Err(_)) | None => return End::Gone,
            },
            response = frames.recv() => match response {
                Some(response) => match &response.terminal {
                    Some(frame) if response.outcome == AgentOutcome::Ok => {
                        if let Err(end) = sink.send_frame(frame, None).await {
                            return end;
                        }
                    },
                    _ => return fail(sink, &response, "read").await,
                },
                None => return close(code::FAILED, "terminal unavailable").into(),
            },
            Some(response) = failures.recv() => return fail(sink, &response, "input").await,
            _ = ping.tick() => {
                if heard.elapsed() >= peer_timeout {
                    return End::Gone;
                }
                if sink.send(Message::Ping(Bytes::new())).await.is_err() {
                    return End::Gone;
                }
            },
            _ = validity.tick() => {
                if state.backend.quiesced() {
                    halt.cancel();
                    return close(code::TRY_AGAIN, "updating").into();
                }
                let auth = state.auth.clone();
                let id = session.id.clone();
                match service::file_work(state, move || auth.still_valid(&id)).await {
                    Ok(Some(true)) => {},
                    Ok(Some(false)) => {
                        halt.cancel();
                        return close(code::UNAUTHENTICATED, "session ended").into();
                    },
                    // An unreadable store says nothing about the session. 4401 would make
                    // the client discard it; reconnecting authenticates afresh.
                    Ok(None) | Err(()) => return close(code::TRY_AGAIN, "sessions unavailable").into(),
                }
            },
        }
    }
}

#[cfg(test)]
#[path = "unit/terminal_socket.rs"]
mod tests;
