use super::*;
use crate::{Backend, DispatchFuture, TerminalRefusal, WebServer, WebSettings, WebStatus};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc as std_mpsc, Mutex,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
};
use tokio_tungstenite::tungstenite::protocol::Role;
use yinz_test_support::Watched;
use yinz_types::web::{Site, WebResponse};

/// The browser's view of a socket.
type Client = WebSocketStream<TcpStream>;

/// What the fake web plugin answers on the gate route.
#[derive(Clone)]
enum Gate {
    Frame(TerminalFrame),
    Status(u16),
}

struct Fake {
    gate: Mutex<Gate>,
    /// The `input` field of the gate's answer. `None` leaves it out.
    gate_input: Mutex<Option<serde_json::Value>>,
    gate_requests: Mutex<Vec<WebRequest>>,
    refusal: Mutex<Option<TerminalRefusal>>,
    /// Frames the owning screen answers, in order. An idle read times out empty.
    frames: Mutex<Option<std_mpsc::Receiver<AgentResponse>>>,
    inputs: Watched<Vec<WebTerminalInput>>,
    input_outcome: Mutex<AgentOutcome>,
    quiesced: AtomicBool,
    /// Each read's `wait_ms`, in order.
    waits: Watched<Vec<u32>>,
    /// Terminals the listener has let go of, which it does once their socket has ended.
    released: Watched<usize>,
}

fn frame(cursor: &str, data: &[u8], snapshot: bool) -> TerminalFrame {
    TerminalFrame {
        cols: 80,
        rows: 24,
        cursor: cursor.into(),
        snapshot,
        snapshot_continues: false,
        supports_kitty_keyboard_protocol: false,
        data: data.into(),
    }
}

fn ok(frame: TerminalFrame) -> AgentResponse {
    let mut response = AgentResponse::new(AgentOutcome::Ok);
    response.terminal = Some(frame);
    response
}

impl Fake {
    fn new() -> (Arc<Self>, std_mpsc::Sender<AgentResponse>) {
        let (frames, receiver) = std_mpsc::channel();
        let fake = Arc::new(Fake {
            gate: Mutex::new(Gate::Frame(frame("g:0", b"snapshot", true))),
            gate_input: Mutex::new(Some(true.into())),
            gate_requests: Mutex::default(),
            refusal: Mutex::default(),
            frames: Mutex::new(Some(receiver)),
            inputs: Watched::default(),
            input_outcome: Mutex::new(AgentOutcome::Ok),
            quiesced: AtomicBool::new(false),
            waits: Watched::default(),
            released: Watched::default(),
        });
        (fake, frames)
    }
}

struct FakeTerminal {
    frames: Mutex<std_mpsc::Receiver<AgentResponse>>,
    inputs: Watched<Vec<WebTerminalInput>>,
    input_outcome: AgentOutcome,
    waits: Watched<Vec<u32>>,
    released: Watched<usize>,
}

impl Drop for FakeTerminal {
    fn drop(&mut self) {
        *self.released.lock() += 1;
    }
}

impl TerminalSession for FakeTerminal {
    fn read(&self, after: Option<String>, wait_ms: u32) -> AgentResponse {
        self.waits.lock().push(wait_ms);
        let frames = self.frames.lock().unwrap();
        frames
            .recv_timeout(Duration::from_millis(wait_ms.into()))
            .unwrap_or_else(|_| ok(frame(&after.unwrap_or_default(), b"", false)))
    }
    fn input(&self, data: WebTerminalInput) -> AgentResponse {
        self.inputs.lock().push(data);
        AgentResponse::new(self.input_outcome)
    }
}

impl Backend for Fake {
    fn dispatch(&self, request: WebRequest) -> DispatchFuture {
        let reply = (request.path == GATE).then(|| {
            self.gate_requests.lock().unwrap().push(request);
            let (status, body) = match self.gate.lock().unwrap().clone() {
                Gate::Frame(frame) => {
                    let mut body = serde_json::json!({"response": ok(frame)});
                    if let Some(input) = self.gate_input.lock().unwrap().clone() {
                        body["input"] = input;
                    }
                    (200, body)
                },
                Gate::Status(status) => (status, serde_json::json!({"error": {"code": "x"}})),
            };
            WebReply::Response(WebResponse {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: body.to_string(),
            })
        });
        Box::pin(async move { reply })
    }
    fn site(&self) -> Option<Arc<Site>> {
        None
    }
    fn quiesced(&self) -> bool {
        self.quiesced.load(Ordering::Acquire)
    }
    fn activate(&self) {}
    fn session_name(&self) -> String {
        "test".into()
    }
    fn open_terminal(
        &self,
        _agent: serde_json::Value,
    ) -> Result<Box<dyn TerminalSession>, TerminalRefusal> {
        if let Some(refusal) = self.refusal.lock().unwrap().clone() {
            return Err(refusal);
        }
        Ok(Box::new(FakeTerminal {
            frames: Mutex::new(self.frames.lock().unwrap().take().expect("one terminal")),
            inputs: self.inputs.clone(),
            input_outcome: *self.input_outcome.lock().unwrap(),
            waits: self.waits.clone(),
            released: self.released.clone(),
        }))
    }
}

struct Served {
    _temp: tempfile::TempDir,
    server: WebServer,
    addr: SocketAddr,
    token: String,
}

async fn serve_with(backend: Arc<Fake>, configure: impl FnOnce(&mut WebSettings)) -> Served {
    let temp = tempfile::tempdir().unwrap();
    crate::auth::password::tests::ready(temp.path());
    let config = yinz_types::input::web::WebConfig {
        port: Some(0),
        ..Default::default()
    };
    let mut settings = WebSettings::from_config(&config, temp.path()).unwrap();
    settings.retry_interval = Duration::from_millis(50);
    settings.header_timeout = Duration::from_secs(3);
    configure(&mut settings);
    let server = WebServer::start(settings, backend, &tokio::runtime::Handle::current());
    let mut status = server.status_receiver();
    let addr = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let WebStatus::Serving { addr } = *status.borrow_and_update() {
                return addr;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("web listener serving");
    let body = r#"{"password":"twelve words long","label":"Phone"}"#;
    let reply = raw(addr, &format!("POST /api/login HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())).await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    let token = serde_json::from_str::<serde_json::Value>(reply.split_once("\r\n\r\n").unwrap().1)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    Served {
        _temp: temp,
        server,
        addr,
        token,
    }
}

async fn serve(backend: Arc<Fake>) -> Served {
    serve_with(backend, |_| {}).await
}

async fn raw(addr: SocketAddr, text: &str) -> String {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(text.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await.unwrap();
        String::from_utf8(bytes).unwrap()
    })
    .await
    .expect("HTTP response")
}

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

fn upgrade_request(origin: &str) -> String {
    format!(
        "GET {PATH} HTTP/1.1\r\nHost: localhost\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n\r\n"
    )
}

/// Upgrades a raw connection, reading the response head byte by byte so no frame is consumed.
async fn connect(addr: SocketAddr) -> Client {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(upgrade_request("http://localhost").as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            assert_eq!(stream.read(&mut byte).await.unwrap(), 1);
            head.push(byte[0]);
        }
    })
    .await
    .expect("upgrade response");
    let head = String::from_utf8(head).unwrap();
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");
    assert!(
        head.contains("sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="),
        "{head}"
    );
    WebSocketStream::from_raw_socket(stream, Role::Client, None).await
}

async fn hello(client: &mut Client, token: &str, after: Option<&str>) {
    let hello = serde_json::json!({
        "token": token,
        "agent": {"id": "live:test:7", "kind": "codex", "session_id": "conversation"},
        "after": after,
    });
    client
        .send(Message::Text(hello.to_string().into()))
        .await
        .unwrap();
}

/// The next text message as JSON, answering pings while waiting.
async fn next_json(client: &mut Client) -> serde_json::Value {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match client
                .next()
                .await
                .expect("socket open")
                .expect("socket message")
            {
                Message::Text(text) => return serde_json::from_str(text.as_str()).unwrap(),
                Message::Ping(_) | Message::Pong(_) => continue,
                other => panic!("expected text, got {other:?}"),
            }
        }
    })
    .await
    .expect("socket message")
}

/// The admitted first frame, after checking the empty read that settles its snapshot.
async fn first_frame(client: &mut Client) -> serde_json::Value {
    let first = next_json(client).await;
    assert_eq!(first["type"], "frame", "{first}");
    let settled = next_json(client).await;
    assert_eq!(settled["terminal"]["cursor"], first["terminal"]["cursor"]);
    assert_eq!(settled["terminal"]["data"], "");
    assert_eq!(settled["terminal"]["snapshot"], false);
    first
}

/// The close code the server sends, skipping any data before it.
async fn close_code(client: &mut Client) -> u16 {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match client.next().await {
                Some(Ok(Message::Close(Some(frame)))) => return u16::from(frame.code),
                Some(Ok(Message::Close(None))) | None | Some(Err(_)) => return 0,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await
    .expect("socket close")
}

fn input(text: &str) -> Message {
    Message::Text(
        serde_json::json!({"type": "input", "data": STANDARD.encode(text)})
            .to_string()
            .into(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_streams_frames_and_writes_input_in_order() {
    let (backend, frames) = Fake::new();
    let served = serve(backend.clone()).await;
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, Some("g:0")).await;
    let first = first_frame(&mut client).await;
    assert_eq!(first["terminal"]["cursor"], "g:0");
    assert_eq!(first["terminal"]["snapshot"], true);
    assert_eq!(first["terminal"]["data"], "c25hcHNob3Q=");
    assert_eq!(first["input"], true);
    {
        // The plugin admitted the stream as this session, for this agent and cursor.
        let requests = backend.gate_requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value =
            serde_json::from_str(requests[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(body["agent"]["id"], "live:test:7");
        assert_eq!(body["after"], "g:0");
        assert_eq!(requests[0].method, WebMethod::Post);
        assert_eq!(requests[0].auth.label, "Phone");
    }
    frames.send(ok(frame("g:3", b"abc", false))).unwrap();
    let delta = next_json(&mut client).await;
    assert_eq!(delta["terminal"]["data"], "YWJj");
    assert_eq!(delta["terminal"]["cursor"], "g:3");

    for text in ["a", "b", "\r", "c"] {
        client.send(input(text)).await.unwrap();
    }
    let inputs = backend.inputs.clone();
    let written = tokio::task::spawn_blocking(move || {
        inputs.wait_until("four ordered inputs", Duration::from_secs(10), |inputs| {
            (inputs.len() == 4).then(|| inputs.clone())
        })
    })
    .await
    .unwrap();
    let expected: Vec<WebTerminalInput> = ["a", "b", "\r", "c"]
        .iter()
        .map(|text| WebTerminalInput::Bytes(STANDARD.encode(text)))
        .collect();
    assert_eq!(written, expected);

    // A replaced agent reports why before closing.
    frames
        .send(AgentResponse::new(AgentOutcome::TargetChanged))
        .unwrap();
    let error = next_json(&mut client).await;
    assert_eq!(error["type"], "error");
    assert_eq!(error["outcome"], "target_changed");
    assert_eq!(close_code(&mut client).await, code::TARGET_CHANGED);
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_upgrade_requires_same_origin_websocket_get() {
    let (backend, _frames) = Fake::new();
    let served = serve(backend.clone()).await;
    let other = raw(served.addr, &upgrade_request("http://evil.example")).await;
    assert!(other.starts_with("HTTP/1.1 403"), "{other}");
    let plain = raw(
        served.addr,
        &format!("GET {PATH} HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert!(plain.starts_with("HTTP/1.1 426"), "{plain}");
    let post = raw(
        served.addr,
        &format!("POST {PATH} HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"),
    )
    .await;
    assert!(post.starts_with("HTTP/1.1 405"), "{post}");
    assert!(backend.gate_requests.lock().unwrap().is_empty());
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_refuses_bad_credentials_and_plugin_refusals() {
    let (backend, _frames) = Fake::new();
    let served = serve(backend.clone()).await;
    let mut client = connect(served.addr).await;
    // Well formed, but never issued.
    hello(&mut client, &format!("yzw1_{}", "A".repeat(43)), None).await;
    assert_eq!(close_code(&mut client).await, code::UNAUTHENTICATED);
    let mut client = connect(served.addr).await;
    client.send(Message::Text("not json".into())).await.unwrap();
    assert_eq!(close_code(&mut client).await, code::INVALID);
    assert!(backend.gate_requests.lock().unwrap().is_empty());

    for (status, expected) in [
        (404, code::REFUSED),
        (403, code::REFUSED),
        (409, code::TARGET_CHANGED),
        (503, code::TRY_AGAIN),
    ] {
        *backend.gate.lock().unwrap() = Gate::Status(status);
        let mut client = connect(served.addr).await;
        hello(&mut client, &served.token, None).await;
        assert_eq!(
            close_code(&mut client).await,
            expected,
            "gate status {status}"
        );
    }
    *backend.gate.lock().unwrap() = Gate::Frame(frame("g:0", b"", true));
    *backend.refusal.lock().unwrap() = Some(TerminalRefusal {
        code: "target_changed".into(),
        message: "gone".into(),
    });
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, None).await;
    assert_eq!(close_code(&mut client).await, code::TARGET_CHANGED);
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_requires_a_first_message() {
    let (backend, _frames) = Fake::new();
    let served = serve(backend).await;
    let mut client = connect(served.addr).await;
    // A late first message is retried, not treated as an ended session.
    assert_eq!(close_code(&mut client).await, code::TRY_AGAIN);
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_reports_failed_input_and_stops_writing() {
    let (backend, _frames) = Fake::new();
    *backend.input_outcome.lock().unwrap() = AgentOutcome::Rejected;
    let served = serve(backend.clone()).await;
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, None).await;
    first_frame(&mut client).await;
    client.send(input("x")).await.unwrap();
    let error = next_json(&mut client).await;
    assert_eq!(
        (error["type"].as_str(), error["outcome"].as_str()),
        (Some("error"), Some("rejected"))
    );
    assert_eq!(close_code(&mut client).await, code::FAILED);
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_pings_past_the_idle_timeout_and_closes_on_stop() {
    let (backend, frames) = Fake::new();
    let served = serve_with(backend, |settings| {
        settings.header_timeout = Duration::from_millis(300);
    })
    .await;
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, None).await;
    first_frame(&mut client).await;
    // Several idle timeouts pass with only pings, which the client answers while reading.
    let pings = tokio::time::timeout(Duration::from_secs(10), async {
        let mut pings = 0;
        while pings < 6 {
            if let Message::Ping(_) = client.next().await.unwrap().unwrap() {
                pings += 1;
            }
        }
        pings
    })
    .await
    .expect("pings");
    assert_eq!(pings, 6);
    frames.send(ok(frame("g:1", b"x", false))).unwrap();
    assert_eq!(next_json(&mut client).await["terminal"]["data"], "eA==");
    served.server.stop();
    assert_eq!(close_code(&mut client).await, code::GOING_AWAY);
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_writes_input_that_crossed_its_lifetime_close() {
    let (backend, _frames) = Fake::new();
    // An idle timeout this long sends no ping during the test, so the close is the next
    // thing the server sends.
    let served = serve_with(backend.clone(), |settings| {
        settings.header_timeout = Duration::from_secs(60);
    })
    .await;
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, None).await;
    first_frame(&mut client).await;
    served.server.stop();
    // The close has arrived, but the client has not read it: a browser that sends just
    // before it processes the close resumes without sending that input again.
    let arrived = tokio::time::timeout(Duration::from_secs(10), client.get_ref().peek(&mut [0]))
        .await
        .expect("the server's close");
    assert_eq!(arrived.unwrap(), 1);
    client.send(input("late")).await.unwrap();
    assert_eq!(close_code(&mut client).await, code::GOING_AWAY);
    let inputs = backend.inputs.clone();
    let written = tokio::task::spawn_blocking(move || {
        inputs.wait_until(
            "input sent before the close was read",
            Duration::from_secs(10),
            |inputs| (!inputs.is_empty()).then(|| inputs.clone()),
        )
    })
    .await
    .unwrap();
    assert_eq!(written, [WebTerminalInput::Bytes(STANDARD.encode("late"))]);
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_drops_a_peer_that_stops_reading() {
    let (backend, frames) = Fake::new();
    let served = serve_with(backend.clone(), |settings| {
        settings.header_timeout = Duration::from_millis(300);
    })
    .await;
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, None).await;
    first_frame(&mut client).await;
    // The peer keeps its connection open and reads nothing more. Output past what the
    // connection's buffers hold then blocks the server's send, where neither the pings
    // nor the peer timeout run: the send itself must give up on the peer.
    let output = vec![0; 3 * (1 << 18)]; // 1 MiB of base64
    for _ in 0..32 {
        frames.send(ok(frame("g:1", &output, false))).unwrap();
    }
    let released = backend.released.clone();
    tokio::task::spawn_blocking(move || {
        released.wait_until(
            "a peer that stopped reading to lose its socket",
            Duration::from_secs(10),
            |released| (*released == 1).then_some(()),
        )
    })
    .await
    .unwrap();
    drop(client);
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_limits_open_sockets_per_session() {
    let (backend, _frames) = Fake::new();
    // Each socket opens its own fake terminal with no frames, which is all the limit counts.
    let served = serve(backend.clone()).await;
    let mut open = vec![];
    for _ in 0..PER_SESSION {
        backend
            .frames
            .lock()
            .unwrap()
            .get_or_insert_with(|| std_mpsc::channel().1);
        let mut client = connect(served.addr).await;
        hello(&mut client, &served.token, None).await;
        first_frame(&mut client).await;
        open.push(client);
    }
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, None).await;
    assert_eq!(close_code(&mut client).await, code::RATE_LIMITED);
    // Closing one frees its place.
    let mut closing = open.pop().unwrap();
    closing.close(None).await.unwrap();
    while closing.next().await.is_some() {}
    backend
        .frames
        .lock()
        .unwrap()
        .get_or_insert_with(|| std_mpsc::channel().1);
    let mut reopened = connect(served.addr).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        hello(&mut reopened, &served.token, None).await;
        let message = tokio::time::timeout(Duration::from_secs(10), reopened.next())
            .await
            .unwrap();
        match message {
            Some(Ok(Message::Text(_))) => break,
            // The server may not have released the closed socket's place yet.
            _ if tokio::time::Instant::now() < deadline => {
                reopened = connect(served.addr).await;
            },
            other => panic!("socket did not reopen: {other:?}"),
        }
    }
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_settles_multipart_snapshots_without_waiting() {
    let (backend, frames) = Fake::new();
    let mut part = frame("part:1", b"part", true);
    part.snapshot_continues = true;
    *backend.gate.lock().unwrap() = Gate::Frame(part);
    let served = serve(backend.clone()).await;
    let mut client = connect(served.addr).await;
    frames.send(ok(frame("capture", b"end", false))).unwrap();
    hello(&mut client, &served.token, None).await;
    let first = next_json(&mut client).await;
    assert_eq!(first["terminal"]["cursor"], "part:1");
    assert_eq!(first["terminal"]["data"], "cGFydA==");
    let body: serde_json::Value = serde_json::from_str(
        backend.gate_requests.lock().unwrap()[0]
            .body
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    assert!(body.get("after").is_none(), "{body}");
    let last = next_json(&mut client).await;
    assert_eq!(
        (&last["terminal"]["cursor"], &last["terminal"]["data"]),
        (&"capture".into(), &"ZW5k".into())
    );
    // The read after the final part reaches the client at once, though empty, so the
    // client can release input. Only then does the stream wait for output.
    let settled = next_json(&mut client).await;
    assert_eq!(
        (&settled["terminal"]["cursor"], &settled["terminal"]["data"]),
        (&"capture".into(), &"".into())
    );
    let waits = backend.waits.clone();
    let waits = tokio::task::spawn_blocking(move || {
        waits.wait_until("a waiting read", Duration::from_secs(10), |waits| {
            (waits.len() >= 3).then(|| waits[..3].to_vec())
        })
    })
    .await
    .unwrap();
    assert_eq!(waits, [1, 1, READ_WAIT_MS]);
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_settles_the_first_frame_of_a_resumed_stream() {
    let (backend, _frames) = Fake::new();
    // A client resuming a multipart snapshot can receive its final part first. That
    // part is no snapshot, and the client still withholds input until the next read.
    *backend.gate.lock().unwrap() = Gate::Frame(frame("g:9", b"end", false));
    let served = serve(backend.clone()).await;
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, Some("part:2")).await;
    let first = first_frame(&mut client).await;
    assert_eq!(
        (&first["terminal"]["snapshot"], &first["terminal"]["data"]),
        (&false.into(), &"ZW5k".into())
    );
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_drops_a_peer_that_stops_answering_pings() {
    let (backend, _frames) = Fake::new();
    let served = serve_with(backend, |settings| {
        settings.header_timeout = Duration::from_millis(300);
    })
    .await;
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, None).await;
    first_frame(&mut client).await;
    // From here the raw connection is read without answering pings. The server's own
    // pings keep the listener's idle timer fresh, so only the missing pongs end it.
    let raw = client.get_mut();
    let ended = tokio::time::timeout(Duration::from_secs(10), async {
        let mut buffer = [0; 256];
        while raw.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
    })
    .await;
    assert!(ended.is_ok(), "a silent peer kept its socket");
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_reports_refused_input_before_closing() {
    let (backend, _frames) = Fake::new();
    let served = serve(backend.clone()).await;
    // Malformed input closes with 4400, after an input error that stops the client's
    // typing instead of dropping it silently.
    let mut client = connect(served.addr).await;
    hello(&mut client, &served.token, None).await;
    first_frame(&mut client).await;
    let empty = serde_json::json!({"type": "input", "data": ""});
    client
        .send(Message::Text(empty.to_string().into()))
        .await
        .unwrap();
    let error = next_json(&mut client).await;
    assert_eq!(
        (error["type"].as_str(), error["source"].as_str()),
        (Some("error"), Some("input")),
        "{error}"
    );
    assert_eq!(close_code(&mut client).await, code::INVALID);
    assert!(backend.inputs.lock().is_empty());
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn terminal_socket_takes_input_only_when_the_plugin_grants_it() {
    let (backend, frames) = Fake::new();
    let served = serve(backend.clone()).await;
    // An answer without the grant, one that predates it, or a non-boolean value admits
    // output only. The client learns so from the first frame.
    for (step, grant) in [None, Some(false.into()), Some("true".into())]
        .into_iter()
        .enumerate()
    {
        *backend.gate_input.lock().unwrap() = grant.clone();
        backend
            .frames
            .lock()
            .unwrap()
            .get_or_insert_with(|| std_mpsc::channel().1);
        let mut client = connect(served.addr).await;
        hello(&mut client, &served.token, None).await;
        let first = first_frame(&mut client).await;
        assert_eq!(first["input"], false, "grant {grant:?}");
        if step == 0 {
            // Output still streams. Later steps read from a closed fake, which is idle.
            frames.send(ok(frame("g:5", b"x", false))).unwrap();
            assert_eq!(next_json(&mut client).await["terminal"]["data"], "eA==");
        }
        client.send(input("x")).await.unwrap();
        let error = next_json(&mut client).await;
        assert_eq!(
            (error["type"].as_str(), error["source"].as_str()),
            (Some("error"), Some("input")),
            "{error}"
        );
        assert_eq!(close_code(&mut client).await, code::REFUSED);
    }
    assert!(backend.inputs.lock().is_empty());
    served.server.stop();
}
