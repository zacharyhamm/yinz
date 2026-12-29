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
    Malformed,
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
    /// Each read's cursor and wait time, in order.
    reads: Watched<Vec<(String, u32)>>,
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
            reads: Watched::default(),
            released: Watched::default(),
        });
        (fake, frames)
    }
}

struct FakeTerminal {
    frames: Mutex<std_mpsc::Receiver<AgentResponse>>,
    inputs: Watched<Vec<WebTerminalInput>>,
    input_outcome: AgentOutcome,
    reads: Watched<Vec<(String, u32)>>,
    released: Watched<usize>,
}

impl Drop for FakeTerminal {
    fn drop(&mut self) {
        *self.released.lock() += 1;
    }
}

impl TerminalSession for FakeTerminal {
    fn read(&self, after: Option<String>, wait_ms: u32) -> AgentResponse {
        let after = after.expect("reads must follow the admitted cursor");
        self.reads.lock().push((after.clone(), wait_ms));
        let frames = self.frames.lock().unwrap();
        frames
            .recv_timeout(Duration::from_millis(wait_ms.into()))
            .unwrap_or_else(|_| ok(frame(&after, b"", false)))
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
                Gate::Malformed => {
                    let mut body =
                        serde_json::json!({"response": ok(frame("g:0", b"", true)), "input": true});
                    body["response"]["terminal"]["data"] = "%%%".into();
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
            reads: self.reads.clone(),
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
    let addr = serving_address(&server).await;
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

async fn serving_address(server: &WebServer) -> SocketAddr {
    let mut status = server.status_receiver();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let WebStatus::Serving { addr } = *status.borrow_and_update() {
                return addr;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("web listener serving")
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

fn upgrade_request(origin: &str, query: &str) -> String {
    format!(
        "GET {PATH}{query} HTTP/1.1\r\nHost: localhost\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {KEY}\r\n\r\n"
    )
}

/// Upgrades a raw connection, reading the response head byte by byte so no frame is consumed.
async fn connect(addr: SocketAddr) -> Client {
    connect_with(addr, "").await
}

const BINARY: &str = "?output=binary-v1";

async fn connect_with(addr: SocketAddr, query: &str) -> Client {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(upgrade_request("http://localhost", query).as_bytes())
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

/// Answer pings while waiting for the next message.
async fn next_message(client: &mut Client) -> Message {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match client
                .next()
                .await
                .expect("socket open")
                .expect("socket message")
            {
                Message::Ping(_) | Message::Pong(_) => continue,
                message => return message,
            }
        }
    })
    .await
    .expect("socket message")
}

async fn next_json(client: &mut Client) -> serde_json::Value {
    let Message::Text(text) = next_message(client).await else {
        panic!("expected JSON text");
    };
    serde_json::from_str(text.as_str()).unwrap()
}

async fn expect_binary(client: &mut Client, expected: &TerminalFrame, input: Option<bool>) {
    let Message::Binary(bytes) = next_message(client).await else {
        panic!("expected binary output");
    };
    let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let (header, data) = bytes[4..].split_at(len);
    let header: serde_json::Value = serde_json::from_slice(header).unwrap();
    let mut envelope = serde_json::json!({"type": "frame", "terminal": expected});
    envelope["terminal"].as_object_mut().unwrap().remove("data");
    if let Some(grant) = input {
        envelope["input"] = grant.into();
    }
    assert_eq!(header, envelope);
    assert_eq!(data, expected.data);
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
    let other = raw(served.addr, &upgrade_request("http://evil.example", "")).await;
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
    let reads = backend.reads.clone();
    let reads = tokio::task::spawn_blocking(move || {
        reads.wait_until("a waiting read", Duration::from_secs(10), |reads| {
            (reads.len() >= 3).then(|| reads[..3].to_vec())
        })
    })
    .await
    .unwrap();
    assert_eq!(
        reads,
        [
            ("part:1".into(), 1),
            ("capture".into(), 1),
            ("capture".into(), READ_WAIT_MS)
        ]
    );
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

#[test]
fn only_one_normalized_binary_v1_hint_selects_binary() {
    for (query, expected) in [
        ("", Output::Text),
        ("output", Output::Text),
        ("output=binary-v2", Output::Text),
        ("output=binary-v1&output=binary-v1", Output::Text),
        ("output=unknown&output=binary-v1", Output::Text),
        ("output=binary-v1&%6futput=", Output::Text),
        ("output=binary-v1", Output::BinaryV1),
        ("x=1&%6futput=binary%2Dv1", Output::BinaryV1),
    ] {
        let normalized = request::normalize(PATH, Some(query)).unwrap();
        assert_eq!(Output::from_query(&normalized.query), expected, "{query}");
    }
}

#[test]
fn binary_v1_matches_the_shared_example_with_arbitrary_or_empty_output() {
    let header = br#"{"type":"frame","terminal":{"cols":120,"rows":40,"cursor":"abc:1024","snapshot":false,"snapshot_continues":false,"supports_kitty_keyboard_protocol":false},"input":true}"#;
    for data in [b"\x00\xff\x1b[".as_slice(), b""] {
        let example = TerminalFrame {
            cols: 120,
            rows: 40,
            ..frame("abc:1024", data, false)
        };
        let message = Output::BinaryV1.encode(&example, Some(true)).unwrap();
        let expected = [b"\x00\x00\x00\xa8".as_slice(), header, data].concat();
        assert_eq!(message, Message::Binary(expected.into()));
    }
}

#[test]
fn binary_v1_bounds_the_encoded_header_and_whole_message_including_prefix() {
    let mut update = frame("é\n", b"", false);
    let encode = |update: &TerminalFrame| Output::BinaryV1.encode(update, None);
    let initial = encode(&update).unwrap().len() - 4;
    update.cursor.push_str(&"x".repeat(1024 - initial));
    assert_eq!(encode(&update).unwrap().len(), 4 + 1024);
    update.cursor.push('x');
    assert!(encode(&update).is_err());
    update.cursor.pop();

    let limit = 4 * 1024 * 1024;
    update.data.resize(limit - 4 - 1024, 0xff);
    assert_eq!(encode(&update).unwrap().len(), limit);
    update.data.push(0);
    assert!(encode(&update).is_err());
    update.data.resize(limit, 0);
    assert!(encode(&update).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_replay_settles_suppresses_idle_reads_and_follows_rollover() {
    let (backend, frames) = Fake::new();
    let mut first = frame("part:1", b"\x00\xff", true);
    first.snapshot_continues = true;
    first.supports_kitty_keyboard_protocol = true;
    *backend.gate.lock().unwrap() = Gate::Frame(first.clone());
    let served = serve(backend.clone()).await;
    let mut client = connect_with(served.addr, "?other=1&%6futput=binary%2Dv1").await;
    let last = frame("g:0", b"end", false);
    let settled = frame("g:0", b"", false);
    let live = frame("g:1", b"\x80", false);
    let rollover = frame("h:0", b"reset", true);
    let caught_up = frame("h:0", b"", false);
    // Queue the entire script before the hello so even the 1 ms reads have their answers.
    for update in [&last, &settled, &settled, &live, &rollover, &caught_up] {
        frames.send(ok(update.clone())).unwrap();
    }
    frames
        .send(AgentResponse::new(AgentOutcome::TargetChanged))
        .unwrap();
    hello(&mut client, &served.token, Some("old:42")).await;
    expect_binary(&mut client, &first, Some(true)).await;
    for update in [&last, &settled, &live, &rollover, &caught_up] {
        expect_binary(&mut client, update, None).await;
    }
    let error = next_json(&mut client).await;
    assert_eq!(error["type"], "error");
    assert_eq!(error["source"], "read");
    assert_eq!(error["outcome"], "target_changed");
    assert_eq!(close_code(&mut client).await, code::TARGET_CHANGED);
    assert_eq!(backend.gate_requests.lock().unwrap().len(), 1);
    assert_eq!(
        *backend.reads.lock(),
        [
            ("part:1".into(), 1),
            ("g:0".into(), 1),
            ("g:0".into(), READ_WAIT_MS),
            ("g:0".into(), READ_WAIT_MS),
            ("g:1".into(), READ_WAIT_MS),
            ("h:0".into(), 1),
            ("h:0".into(), READ_WAIT_MS),
        ]
    );
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_resume_settles_a_final_part_and_requires_an_explicit_grant() {
    let (backend, _frames) = Fake::new();
    let last = frame("g:9", b"end", false);
    *backend.gate.lock().unwrap() = Gate::Frame(last.clone());
    let served = serve(backend.clone()).await;
    for grant in [
        Some(false.into()),
        Some("true".into()),
        None,
        Some(true.into()),
    ] {
        let granted = grant == Some(true.into());
        *backend.gate_input.lock().unwrap() = grant;
        backend
            .frames
            .lock()
            .unwrap()
            .get_or_insert_with(|| std_mpsc::channel().1);
        let mut client = connect_with(served.addr, BINARY).await;
        hello(&mut client, &served.token, Some("part:2")).await;
        expect_binary(&mut client, &last, Some(granted)).await;
        expect_binary(&mut client, &frame("g:9", b"", false), None).await;
        client.send(input("x")).await.unwrap();
        if granted {
            let inputs = backend.inputs.clone();
            tokio::task::spawn_blocking(move || {
                inputs.wait_until("granted input", Duration::from_secs(10), |inputs| {
                    (!inputs.is_empty()).then_some(())
                })
            })
            .await
            .unwrap();
            assert_eq!(
                *backend.inputs.lock(),
                [WebTerminalInput::Bytes(STANDARD.encode("x"))]
            );
        } else {
            let error = next_json(&mut client).await;
            assert_eq!(error["type"], "error");
            assert_eq!(error["source"], "input");
            assert_eq!(close_code(&mut client).await, code::REFUSED);
            assert!(backend.inputs.lock().is_empty());
        }
    }
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_requires_a_strict_text_hello_and_valid_admission() {
    let (backend, _frames) = Fake::new();
    let served = serve(backend.clone()).await;
    let extra = serde_json::json!({"token": served.token, "agent": {}, "output": "binary-v1"});
    for invalid in [
        Message::text(extra.to_string()),
        Message::binary(b"{}".as_slice()),
    ] {
        let mut client = connect_with(served.addr, BINARY).await;
        client.send(invalid).await.unwrap();
        assert_eq!(close_code(&mut client).await, code::INVALID);
    }
    assert!(backend.gate_requests.lock().unwrap().is_empty());
    for gate in [Gate::Malformed, Gate::Status(403)] {
        *backend.gate.lock().unwrap() = gate;
        let mut client = connect_with(served.addr, BINARY).await;
        hello(&mut client, &served.token, None).await;
        let Message::Close(Some(close)) = next_message(&mut client).await else {
            panic!("refused gate must close without sending a frame");
        };
        assert_eq!(u16::from(close.code), code::REFUSED);
    }
    assert!(backend.frames.lock().unwrap().is_some());
    *backend.gate.lock().unwrap() = Gate::Frame(frame(&"x".repeat(1024), b"", false));
    let mut client = connect_with(served.addr, BINARY).await;
    hello(&mut client, &served.token, None).await;
    let error = next_json(&mut client).await;
    assert_eq!(error["type"], "error");
    assert_eq!(error["source"], "read");
    assert_eq!(close_code(&mut client).await, code::FAILED);
    assert!(backend.reads.lock().is_empty());
    served.server.stop();
}

#[tokio::test(flavor = "multi_thread")]
async fn binary_update_rollover_resumes_without_replaying_input() {
    let (backend, frames) = Fake::new();
    let served = serve(backend.clone()).await;
    let mut client = connect_with(served.addr, BINARY).await;
    hello(&mut client, &served.token, None).await;
    expect_binary(&mut client, &frame("g:0", b"snapshot", true), Some(true)).await;
    expect_binary(&mut client, &frame("g:0", b"", false), None).await;
    client.send(input("x")).await.unwrap();
    let inputs = backend.inputs.clone();
    tokio::task::spawn_blocking(move || {
        inputs.wait_until("write before update", Duration::from_secs(10), |inputs| {
            (!inputs.is_empty()).then_some(())
        })
    })
    .await
    .unwrap();
    backend.quiesced.store(true, Ordering::Release);
    // The listener closes its generation (1001) or the socket's own
    // validity check observes the update first (1013).
    assert!(matches!(
        close_code(&mut client).await,
        code::GOING_AWAY | code::TRY_AGAIN
    ));
    drop(client);
    drop(frames);
    let mut status = served.server.status_receiver();
    tokio::time::timeout(
        Duration::from_secs(10),
        status.wait_for(|s| *s == WebStatus::Quiesced),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(backend.gate_requests.lock().unwrap().len(), 1);

    let delta = frame("g:1", b"x", false);
    *backend.gate.lock().unwrap() = Gate::Frame(delta.clone());
    *backend.frames.lock().unwrap() = Some(std_mpsc::channel().1);
    backend.quiesced.store(false, Ordering::Release);
    let addr = serving_address(&served.server).await;
    let mut resumed = connect_with(addr, BINARY).await;
    hello(&mut resumed, &served.token, Some("g:0")).await;
    expect_binary(&mut resumed, &delta, Some(true)).await;
    let body: serde_json::Value = serde_json::from_str(
        backend.gate_requests.lock().unwrap()[1]
            .body
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["after"], "g:0");
    expect_binary(&mut resumed, &frame("g:1", b"", false), None).await;
    assert_eq!(
        *backend.inputs.lock(),
        [WebTerminalInput::Bytes(STANDARD.encode("x"))]
    );
    served.server.stop();
}

/// Feed the exact messages from both encoders to Firefox. Timings are
/// descriptive only. The byte and replay comparisons are assertions.
#[test]
#[ignore = "needs Playwright and Firefox; see docs/WEB.md"]
fn measure_terminal_output() {
    use std::hint::black_box;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    let mut samples = Vec::new();
    for size in [1, 1024, 65536, 131072] {
        let multipart = size > 65536;
        let mut parts = Vec::new();
        for (index, data) in vec![b'x'; size].chunks(65536).enumerate() {
            let mut part = frame("abc:1024", data, multipart && index == 0);
            part.snapshot_continues = part.snapshot;
            if index == 1 {
                part.cursor = "abc:2048".into();
            }
            parts.push((part, (multipart && index == 0).then_some(true)));
        }
        if multipart {
            parts.push((frame("abc:2048", b"", false), None));
        }
        let mut messages = Vec::new();
        for (part, grant) in &parts {
            let Message::Text(text) = Output::Text.encode(part, *grant).unwrap() else {
                unreachable!()
            };
            let Message::Binary(binary) = Output::BinaryV1.encode(part, *grant).unwrap() else {
                unreachable!()
            };
            messages.push(serde_json::json!([text.as_str(), STANDARD.encode(binary)]));
        }
        let repeats = if size <= 1024 { 1024 } else { 16 };
        let mut times = [Vec::new(), Vec::new()];
        let mut order = [Output::Text, Output::BinaryV1];
        for round in 0..10 {
            for output in order {
                let start = Instant::now();
                for _ in 0..repeats {
                    for (part, grant) in &parts {
                        black_box(output.encode(black_box(part), *grant).unwrap());
                    }
                }
                if round > 0 {
                    times[usize::from(output == Output::BinaryV1)]
                        .push(start.elapsed().as_secs_f64() * 1e6 / f64::from(repeats));
                }
            }
            order.reverse();
        }
        let encode_us = times.map(|mut batch| {
            batch.sort_by(f64::total_cmp);
            batch[batch.len() / 2]
        });
        samples.push(serde_json::json!({"size":size, "messages":messages, "encode_us":encode_us}));
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let assets = tempfile::tempdir().unwrap();
    yinz_runtime::builtin_generation::install(assets.path()).unwrap();
    let mut child = Command::new("node")
        .current_dir(root)
        .arg("yinz-builtins/src/unit/web/browser/terminal-measure.mjs")
        .arg(assets.path().join("plugins/builtins/web/static"))
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), &samples).unwrap();
    assert!(child.wait().unwrap().success());
}
