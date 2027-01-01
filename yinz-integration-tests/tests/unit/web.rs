use std::{
    ffi::OsString,
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    time::Duration,
};
use yinz_integration_tests::hook_fixtures::flat_hook;
use yinz_integration_tests::{claim_first_terminal_and_wait_for_prompt, TestRunner, TERMINAL_SIZE};
use yinz_runtime::errors::prelude::*;
use yinz_test_support::{deadlines, default_timeout, Watched};
use yinz_types::{input::actions::Action, internal_ids::TerminalId};
use yinz_web::{auth::password, listener_file::ListenerRecord};
use zeroize::Zeroizing;

// Polling durable records is intentional: they are written by the server on its own runtime.
// Feed observations into Watched; every test waits on a predicate and joins its observer.
struct Records {
    values: Watched<Vec<ListenerRecord>>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    observer: Option<std::thread::JoinHandle<()>>,
}
impl Records {
    fn new(dir: PathBuf) -> Self {
        let values = Watched::new(Vec::new());
        let output = values.clone();
        let (cancel, mut cancelled) = tokio::sync::oneshot::channel();
        let observer = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap().block_on(async {
                let mut tick = tokio::time::interval(Duration::from_millis(20));
                loop {
                    tokio::select! {
                        _ = &mut cancelled => break,
                        _ = tick.tick() => {
                            let records = std::fs::read_dir(dir.join("web/listeners")).into_iter().flatten()
                                .filter_map(|e| std::fs::read(e.ok()?.path()).ok())
                                .filter_map(|b| serde_json::from_slice(&b).ok()).collect();
                            *output.lock() = records;
                        }
                    }
                }
            });
        });
        Self {
            values,
            cancel: Some(cancel),
            observer: Some(observer),
        }
    }
    fn serving(&self, session: &str) -> SocketAddr {
        self.values.wait_until(
            "session's web listener record",
            default_timeout(),
            |records| {
                records
                    .iter()
                    .find(|r| r.session == session)
                    .map(|r| r.address)
            },
        )
    }
    fn empty(&self) {
        self.values
            .wait_until("owned listener records removed", default_timeout(), |r| {
                r.is_empty().then_some(())
            });
    }
}
impl Drop for Records {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
        self.observer.take().unwrap().join().unwrap();
    }
}
fn private_data() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    yinz_runtime::builtin_generation::install(temp.path()).unwrap();
    temp
}
fn set(dir: &Path) {
    password::write(dir, &Zeroizing::new("integration password".into())).unwrap();
}
fn get(addr: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

fn api(addr: SocketAddr, method: &str, path: &str, token: Option<&str>, body: &str) -> String {
    api_headers(addr, method, path, token, body, "")
}
fn api_headers(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
    extra: &str,
) -> String {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(25)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let authorization = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    write!(stream,"{method} {path} HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost\r\nContent-Type: application/json\r\n{authorization}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}
fn login(addr: SocketAddr) -> String {
    let reply = api(
        addr,
        "POST",
        "/api/login",
        None,
        r#"{"password":"integration password","label":"Phone"}"#,
    );
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    serde_json::from_str::<serde_json::Value>(reply.split_once("\r\n\r\n").unwrap().1).unwrap()
        ["token"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn enabled_health_starting_rename_clear_and_terminal_usable() {
    let dir = private_data();
    set(dir.path());
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!(
            "web {{ enabled true; port 0; plugin \"file:{}/missing-web-app/plugin.kdl\"; }}",
            dir.path().display()
        ))
        .start();
    let terminal = claim_first_terminal_and_wait_for_prompt(&session);
    let addr = records.serving(session.session_name());
    let reply = get(addr, "/healthz");
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(reply.contains("\"ok\":true"));
    assert!(reply.contains("x-content-type-options: nosniff"));
    let reply = get(addr, "/");
    assert!(reply.starts_with("HTTP/1.1 503"));
    assert!(
        reply.contains("Yinz web is starting") || reply.contains("Yinz web is unavailable"),
        "{reply}"
    );
    terminal.output(b"WEB TERMINAL STILL USABLE\r\n");
    session.wait_until("terminal usable without web app", |g| {
        g.contains("WEB TERMINAL STILL USABLE")
    });
    let renamed = format!("{}-renamed", session.session_name());
    assert_eq!(
        session
            .run_actions_reporting(vec![Action::RenameSession {
                name: renamed.clone().into()
            }])
            .0,
        0
    );
    assert_eq!(records.serving(&renamed), addr);
    assert!(get(addr, "/healthz").contains(&renamed));
    password::clear(dir.path()).unwrap();
    records.empty();
    assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_err());
    session.quit();
}

#[test]
fn missing_invalid_password_then_write_binds_and_config_waits_for_next_start() {
    let dir = private_data();
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start();
    claim_first_terminal_and_wait_for_prompt(&session);
    assert!(records.values.get().is_empty());
    assert_eq!(
        password::read_state(dir.path()),
        password::PasswordState::Missing
    );
    yinz_runtime::shared::ensure_secure_dir(&dir.path().join("web")).unwrap();
    std::fs::write(dir.path().join("web/password"), "invalid").unwrap();
    assert!(matches!(
        password::read_state(dir.path()),
        password::PasswordState::Invalid(_)
    ));
    assert!(records.values.get().is_empty());
    set(dir.path());
    let addr = records.serving(session.session_name());
    assert_eq!(
        session
            .run_actions_reporting(vec![Action::Reconfigure {
                config: "web { enabled false; port 1; }".into(),
                write_to_disk: false
            }])
            .0,
        0
    );
    assert!(get(addr, "/healthz").starts_with("HTTP/1.1 200"));
    session.quit();
    records.empty();
    let mut disabled = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .start();
    claim_first_terminal_and_wait_for_prompt(&disabled);
    assert!(records.values.get().is_empty());
    disabled.quit();
}

#[test]
fn two_sessions_share_password_and_take_over_port_after_shutdown() {
    let dir = private_data();
    set(dir.path());
    let records = Records::new(dir.path().to_owned());
    let mut first = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start();
    claim_first_terminal_and_wait_for_prompt(&first);
    let addr = records.serving(first.session_name());
    let mut second = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("web {{ enabled true; port {}; }}", addr.port()))
        .start();
    claim_first_terminal_and_wait_for_prompt(&second);
    assert!(get(addr, "/healthz").contains(first.session_name()));
    let survivor = login(addr);
    let revoked = login(addr);
    assert!(api(addr, "POST", "/api/logout", Some(&revoked), "{}").starts_with("HTTP/1.1 204"));
    first.quit();
    assert_eq!(records.serving(second.session_name()), addr);
    assert!(api(addr, "GET", "/api/session", Some(&survivor), "").starts_with("HTTP/1.1 200"));
    assert!(api(addr, "GET", "/api/session", Some(&revoked), "").starts_with("HTTP/1.1 401"));
    assert!(get(addr, "/healthz").contains(second.session_name()));
    second.quit();
    records.empty();
}

#[test]
fn bearer_sessions_cross_live_servers_logout_all_password_rotation_and_clear() {
    let dir = private_data();
    set(dir.path());
    let records = Records::new(dir.path().to_owned());
    let mut first = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start();
    claim_first_terminal_and_wait_for_prompt(&first);
    let a = records.serving(first.session_name());
    let mut second = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start();
    claim_first_terminal_and_wait_for_prompt(&second);
    let b = records.serving(second.session_name());
    let token = login(a);
    assert!(api(b, "GET", "/api/session", Some(&token), "").starts_with("HTTP/1.1 200"));
    assert!(api(b, "POST", "/api/logout", Some(&token), "{}").starts_with("HTTP/1.1 204"));
    assert!(api(a, "GET", "/api/session", Some(&token), "").starts_with("HTTP/1.1 401"));
    let token = login(a);
    let other = login(b);
    assert!(api(a, "POST", "/api/logout-all", Some(&token), "{}").starts_with("HTTP/1.1 204"));
    assert!(api(b, "GET", "/api/session", Some(&other), "").starts_with("HTTP/1.1 401"));
    let token = login(a);
    set(dir.path());
    assert!(api(b, "GET", "/api/session", Some(&token), "").starts_with("HTTP/1.1 401"));
    password::clear(dir.path()).unwrap();
    records.empty();
    assert!(TcpStream::connect(a).is_err());
    assert!(TcpStream::connect(b).is_err());
    first.quit();
    second.quit();
}

fn public_request(addr: SocketAddr, method: &str, path: &str, extra: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(25)))
        .unwrap();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{extra}\r\n"
    )
    .unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();
    reply
}

fn wait_public(addr: SocketAddr, path: &str, text: &str) {
    wait_http("web publication", || get(addr, path).contains(text));
}

fn wait_http(what: &str, mut ready: impl FnMut() -> bool + Send) {
    let published = Watched::new(false);
    let observed = published.clone();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap()
                .block_on(async {
                    let deadline = tokio::time::Instant::now() + default_timeout();
                    let mut tick = tokio::time::interval(Duration::from_millis(20));
                    loop {
                        tick.tick().await;
                        if ready() {
                            *observed.lock() = true;
                            break;
                        }
                        if tokio::time::Instant::now() >= deadline {
                            break;
                        }
                    }
                });
        });
        published.wait_until(what, default_timeout(), |ready| ready.then_some(()));
    });
}
fn web_plugin_operation(
    session: &yinz_integration_tests::TestSession,
    source: &Path,
    operation: yinz_types::cli::PluginOperation,
) {
    let response = yinz_client::store_client::plugin_request(
        &session.session_target(),
        yinz_types::cli::PluginRequest {
            operation,
            target: Some(source.display().to_string()),
            configuration: None,
            fallback: Some(yinz_types::input::layout::RunPlugin {
                location: yinz_types::input::layout::RunPluginLocation::File(source.to_owned()),
                ..Default::default()
            }),
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap();
    assert!(!response.plugins.is_empty(), "{response:?}");
}

#[test]
fn web_transport_authenticated_external_fixture_and_native_frozen_site() {
    yinz_integration_tests::test_env::init();
    let dir = private_data();
    set(dir.path());
    let plugin_dir = tempfile::tempdir().unwrap();
    let root = yinz_test_support::stage_sdk_peer(
        plugin_dir.path(),
        "transport",
        r#"permissions "RunCommands""#,
    );
    let source = root.join("plugin.kdl");
    let manifest = std::fs::read_to_string(&source).unwrap();
    std::fs::write(
        &source,
        manifest.replace(r#""transport""#, r#""transport" "frozen page""#),
    )
    .unwrap();
    std::fs::create_dir(root.join("static")).unwrap();
    std::fs::write(root.join("static/app.js"), "frozen javascript").unwrap();
    let url = format!("file:{}", source.display());
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    claim_first_terminal_and_wait_for_prompt(&session);
    let addr = records.serving(session.session_name());
    let token = login(addr);
    assert!(api(addr, "GET", "/api/echo", None, "").starts_with("HTTP/1.1 401"));
    // Public readiness polling cannot dispatch a guest request or disturb the counter.
    wait_public(addr, "/", "frozen page");
    let reply = api_headers(
        addr,
        "GET",
        "/api/echo?x=a&x=b",
        Some(&token),
        "",
        "Cookie: guest-secret-cookie\r\nTailscale-User-Login: guest-secret-proxy\r\n",
    );
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(reply.contains("x-yinz-test: sdk"));
    assert!(reply.contains("cache-control: no-store"));
    let value: serde_json::Value =
        serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(value["count"], 1);
    assert_eq!(value["ready"], true);
    assert_eq!(value["request"]["query"]["x"], "b");
    assert_eq!(value["request"]["query_pairs"].as_array().unwrap().len(), 2);
    assert_eq!(
        value["request"]["server"]["session"],
        session.session_name()
    );
    assert!(value["request"]["headers"].get("authorization").is_none());
    assert!(!value.to_string().contains(&token));
    assert!(!value.to_string().contains("guest-secret"));
    let asset = get(addr, "/static/app.js");
    assert!(asset.ends_with("frozen javascript"), "{asset}");
    let etag = asset
        .lines()
        .find_map(|line| line.strip_prefix("etag: "))
        .unwrap()
        .trim();
    let head = public_request(addr, "HEAD", "/static/app.js", "");
    assert!(head.starts_with("HTTP/1.1 200"));
    assert!(head.ends_with("\r\n\r\n"));
    let cached = public_request(
        addr,
        "GET",
        "/static/app.js",
        &format!("If-None-Match: {etag}\r\n"),
    );
    assert!(cached.starts_with("HTTP/1.1 304"));
    let next = api(addr, "GET", "/api/echo", Some(&token), "");
    let next: serde_json::Value =
        serde_json::from_str(next.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(next["count"], 2);
    assert!(api(addr, "GET", "/api/deferred", Some(&token), "").starts_with("HTTP/1.1 200"));
    assert!(api(addr, "GET", "/api/invalid", Some(&token), "").starts_with("HTTP/1.1 502"));
    let timed_out = api(addr, "GET", "/api/timeout", Some(&token), "");
    assert!(timed_out.starts_with("HTTP/1.1 504"), "{timed_out}");
    // The fixture publishes only after admitting the pending call. Reload must resolve it
    // promptly, and the next generation starts its own counter and site.
    std::thread::scope(|scope| {
        let token = &token;
        let pending = scope.spawn(move || api(addr, "GET", "/api/hold", Some(token), ""));
        wait_public(addr, "/pending", "pending request admitted");
        let replacement = std::fs::read_to_string(&source)
            .unwrap()
            .replace("frozen page", "replacement page");
        std::fs::write(&source, replacement).unwrap();
        web_plugin_operation(&session, &source, yinz_types::cli::PluginOperation::Reload);
        assert!(pending.join().unwrap().starts_with("HTTP/1.1 503"));
    });
    wait_public(addr, "/", "replacement page");
    let next = api(addr, "GET", "/api/echo", Some(&token), "");
    let next: serde_json::Value =
        serde_json::from_str(next.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(next["count"], 1);
    std::thread::scope(|scope| {
        let token = &token;
        let pending = scope.spawn(move || api(addr, "GET", "/api/hold", Some(token), ""));
        wait_public(addr, "/pending", "pending request admitted");
        web_plugin_operation(&session, &source, yinz_types::cli::PluginOperation::Stop);
        assert!(pending.join().unwrap().starts_with("HTTP/1.1 503"));
    });
    session.quit();
    records.empty();
}

// This handler answers HTTP only after the matching native AgentView response.
#[track_caller]
fn web_agents_call(
    addr: SocketAddr,
    token: &str,
    operation: serde_json::Value,
) -> serde_json::Value {
    let response = api(
        addr,
        "POST",
        "/api/agents",
        Some(token),
        &operation.to_string(),
    );
    assert!(
        response.starts_with("HTTP/1.1 200"),
        "{operation}: {response}\n{}",
        std::fs::read_to_string(yinz_integration_tests::test_env::log_file_path())
            .unwrap_or_default()
    );
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}
/// Owner-scoped retained history the native views read back. Its session ID matches the live
/// identity `report_codex_session_start` reports.
fn seed_retained_run(
    dir: &Path,
    session_name: &str,
    pane_id: u32,
) -> agent_proto::agents::AgentRun {
    seed_run(
        dir,
        session_name,
        pane_id,
        None,
        "Native web retained conversation",
    )
}

fn seed_run(
    dir: &Path,
    session_name: &str,
    pane_id: u32,
    cwd: Option<&Path>,
    message: &str,
) -> agent_proto::agents::AgentRun {
    use agent_proto::{
        agents::{rows, AgentRun, RunEntry, RunEntryKind, RunOutcome},
        store,
    };
    use yinz_types::plugin_data::REV_ABSENT;
    let data = yinz_storage::data_access::DataAccess::sqlite(dir);
    for definition in store::shared_defs() {
        data.plugin_data()
            .define_entity(store::SHARED, "test", &definition, false)
            .unwrap();
    }
    let run = AgentRun {
        id: "codex:web-native".into(),
        pane_id,
        yinz_session_name: session_name.into(),
        host_id: yinz_integration_tests::test_env::host_id(),
        origin_run_id: None,
        previous_run_id: Some("previous".into()),
        start_cwd: None,
        session_id: "web-native".into(),
        kind: "codex".into(),
        cwd: cwd.map(|path| path.to_str().unwrap().to_owned()),
        host: None,
        settings: Default::default(),
        bubblewrap: None,
        started_at_ms: 100,
        ended_at_ms: Some(200),
        outcome: RunOutcome::Completed,
        revision: 1,
        summarized_revision: 0,
        summary: None,
        entries: vec![RunEntry {
            worker_id: None,
            conversation_turn_id: None,
            revision: 1,
            event_id: None,
            kind: RunEntryKind::Message,
            text: message.into(),
            created_at_ms: Some(150),
            tool: None,
        }],
    };
    data.plugin_data()
        .apply(store::SHARED, &rows::run_mutations(&run, REV_ABSENT))
        .unwrap();
    run
}
/// Establish a live codex identity, session ID `web-native`, on a fake terminal pane.
fn report_codex_session_start(session: &yinz_integration_tests::TestSession, terminal: TerminalId) {
    report_session_start(session, terminal, "codex", "web-native");
}

fn report_session_start(
    session: &yinz_integration_tests::TestSession,
    terminal: TerminalId,
    kind: &str,
    conversation: &str,
) {
    report_session_start_in(session, terminal, kind, conversation, None);
}

fn report_session_start_in(
    session: &yinz_integration_tests::TestSession,
    terminal: TerminalId,
    kind: &str,
    conversation: &str,
    cwd: Option<&std::path::Path>,
) {
    // Use the real report IPC contract; the in-process CLI action builder reads hook
    // JSON before the fake client's stdin exists.
    use serde_json::json;
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::agent::{
        hook_outcome,
        report::{AgentReport, AgentReportState},
        AgentEvent, HookOutcome,
    };
    let hook = flat_hook(json!({
        "hook_event_name": "SessionStart",
        "session_id": conversation,
        "model": "gpt-5",
        "effort": "high",
        "cwd": cwd.map(|path| path.to_str().unwrap().to_owned()),
        "source": "startup",
    }));
    let trace = yinz_agent_runtime::report::ReportTrace::new(std::time::Instant::now(), None);
    let socket = yinz_ipc::consts::ipc_connect(
        &yinz_integration_tests::test_env::paths()
            .socket_dir()
            .to_path_buf()
            .join(session.session_name()),
    )
    .unwrap();
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(socket);
    let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    receiver.set_recv_timeout(Some(default_timeout())).unwrap();
    sender
        .send_client_msg(ClientToServerMsg::AgentReport(AgentReport {
            report_id: trace.report_id,
            pane_id: yinz_types::pane_id::PaneId::Terminal(terminal),
            state: match hook_outcome(kind, &hook) {
                HookOutcome::Reported(agent) => AgentReportState::Set(agent),
                _ => panic!("session start"),
            },
            event: Some(AgentEvent::from_hook(
                kind,
                terminal,
                &hook,
                serde_json::to_string(&hook).unwrap(),
            )),
            trace: false,
            process_id: trace.process_id,
            kind: kind.into(),
        }))
        .unwrap();
    assert!(matches!(
        receiver.recv_server_msg(),
        IpcRecv::Msg(ServerToClientMsg::AgentReportAccepted { .. }, _)
    ));
}
#[test]
fn web_agents_configured_external_fixture_native_list_history_guarded_screen_and_detached_focus() {
    use serde_json::json;
    yinz_integration_tests::test_env::init();
    let dir = private_data();
    set(dir.path());
    let run = seed_retained_run(dir.path(), "retained-session", 1);
    let plugin_dir = tempfile::tempdir().unwrap();
    let source = yinz_test_support::stage_sdk_peer(
        plugin_dir.path(),
        "agents",
        r#"permissions "RunCommands""#,
    );
    let url = format!("file:{}", source.display());
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("plugins {{ native-web-fixture location={url:?} {{ shared true; }}; }}\nweb {{ enabled true; port 0; plugin \"native-web-fixture\"; }}"))
        .start();
    let terminal = claim_first_terminal_and_wait_for_prompt(&session);
    let addr = records.serving(session.session_name());
    let token = login(addr);
    wait_public(addr, "/", "native agent fixture ready");
    let empty = web_agents_call(addr, &token, json!({"op":"list"}));
    assert_eq!(empty["ok"]["session"], session.session_name());
    assert_eq!(empty["ok"]["agents"], json!([]));
    let history = web_agents_call(
        addr,
        &token,
        json!({"op":"history","run":run.id,"tz":"UTC"}),
    );
    assert_eq!(
        history["ok"]["events"][0]["markdown"],
        "Native web retained conversation"
    );
    assert_eq!(history["ok"]["previous_run"], "previous");
    report_codex_session_start(&session, terminal.terminal_id());
    terminal.output(b"WEB GUARDED READ CONTENT\r\n");
    session.wait_until("native agent screen content", |s| {
        s.contains("WEB GUARDED READ CONTENT")
    });
    let list = web_agents_call(addr, &token, json!({"op":"list"}));
    let agent = list["ok"]["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["ref"]["session_id"] == "web-native")
        .unwrap();
    let reference = agent["ref"].clone();
    let read = web_agents_call(addr, &token, json!({"op":"screen","agent":reference}));
    assert_eq!(read["ok"]["response"]["outcome"], "ok");
    assert!(read["ok"]["response"]["output"]
        .as_str()
        .unwrap()
        .contains("WEB GUARDED READ CONTENT"));
    let focus = web_agents_call(addr, &token, json!({"op":"focus","agent":reference}));
    assert_eq!(focus["ok"], true);
    let mut stale = reference.clone();
    stale["kind"] = json!("claude");
    assert_eq!(
        web_agents_call(
            addr,
            &token,
            json!({"op":"keys","agent":stale,"keys":["enter"]})
        )["error"]["code"],
        "target_changed"
    );
    session.detach_main_client();
    assert_eq!(
        web_agents_call(addr, &token, json!({"op":"list"}))["ok"]["agents"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        web_agents_call(addr, &token, json!({"op":"screen","agent":reference}))["ok"]["response"]
            ["outcome"],
        "ok"
    );
    let focus = web_agents_call(addr, &token, json!({"op":"focus","agent":reference}));
    assert_eq!(focus["error"]["code"], "unavailable");
    assert_eq!(focus["error"]["message"], "No terminal attached");
    session.quit();
    records.empty();
}

#[test]
fn web_sdk_authenticated_routes_pages_assets_and_failures() {
    use serde_json::json;
    yinz_integration_tests::test_env::init();
    let dir = private_data();
    set(dir.path());
    let plugin_dir = tempfile::tempdir().unwrap();
    let source = yinz_integration_tests::test_env::stage_example(plugin_dir.path(), "custom-web");
    let url = format!("file:{}", source.display());
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    claim_first_terminal_and_wait_for_prompt(&session);
    let addr = records.serving(session.session_name());
    let token = login(addr);
    wait_public(addr, "/", "SDK ready");
    let page = get(addr, "/");
    assert!(page.contains("&lt;SDK&gt;"));
    assert!(page.contains("\\u003c/script\\u003e"));
    assert!(page.contains("form-action 'none'"));
    assert!(get(addr, "/static/app.js").ends_with("sdk asset"));
    assert!(api(addr, "GET", "/api/echo/7", None, "").starts_with("HTTP/1.1 401"));
    let response = api(addr, "GET", "/api/echo/7", Some(&token), "");
    assert!(response.ends_with("GET:7"), "{response}");
    // GET fallback preserves HEAD; explicit method rank is applied after path specificity.
    for (path, status, length) in [
        ("/api/echo/literal", 200, 4),
        ("/api/override", 202, 13),
        ("/api/deferred", 200, 8),
        ("/api/missing", 404, 30),
    ] {
        let response = api(addr, "HEAD", path, Some(&token), "");
        assert!(
            response.starts_with(&format!("HTTP/1.1 {status}")),
            "{response}"
        );
        assert!(response.ends_with("\r\n\r\n"), "{response}");
        if status != 404 {
            assert!(
                response.contains(&format!("content-length: {length}\r\n")),
                "{response}"
            );
        }
        assert!(response.contains("cache-control: no-store"));
        assert!(response.contains("default-src 'none'"));
    }
    for method in ["GET", "POST"] {
        assert!(api(addr, method, "/api/only-head", Some(&token), "").starts_with("HTTP/1.1 404"));
    }
    for path in ["/api/raised", "/api/rejected"] {
        let response = api(addr, "GET", path, Some(&token), "");
        assert!(response.starts_with("HTTP/1.1 500"));
        assert!(!response.contains("hidden"));
    }
    for (body, status, expected) in [
        ("null", 200, json!(null)),
        (r#"{"items":[1,true]}"#, 200, json!({"items":[1,true]})),
        ("{", 400, json!({"error":{"code":"bad_json"}})),
    ] {
        let reply = call(addr, "POST", "/api/json", Some(&token), body);
        assert_eq!(reply.status, status, "{reply}");
        assert_eq!(
            reply.header("content-type"),
            Some("application/json; charset=utf-8")
        );
        assert_eq!(reply.json(), expected);
    }
    assert!(api(addr, "POST", "/api/republish", Some(&token), "{}").starts_with("HTTP/1.1 200"));
    wait_public(addr, "/", "updated");
    if let Some(script) = std::env::var_os("YINZ_WEB_BROWSER_SMOKE") {
        let result = std::process::Command::new("python")
            .arg(script)
            .arg(addr.to_string())
            .status()
            .unwrap();
        assert!(result.success(), "supplementary Firefox smoke failed");
    }
    session.quit();
    records.empty();
}

#[path = "web_http.rs"]
mod http;
use http::*;
#[path = "web_panes.rs"]
mod panes;
use panes::{Pane, Panes};
impl Reply {
    #[track_caller]
    fn error_code(&self, status: u16) -> String {
        assert_eq!(self.status, status, "{self}");
        self.json()["error"]["code"].as_str().unwrap().into()
    }
}

#[track_caller]
fn call_ok(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: &str,
    body: &str,
) -> serde_json::Value {
    let reply = call(addr, method, path, Some(token), body);
    assert_eq!(
        reply.status,
        200,
        "{method} {path}: {reply}\n{}",
        std::fs::read_to_string(yinz_integration_tests::test_env::log_file_path())
            .unwrap_or_default()
    );
    reply.json()
}
fn query(path: &str, pairs: &[(&str, &str)]) -> String {
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    format!("{path}?{encoded}")
}

/// The native terminal socket against the builtin plugin's gate route: its input grant,
/// a multipart snapshot and its settling read, live output, and a guarded write's refusal.
fn terminal_socket_streams_the_builtin_terminal(
    addr: SocketAddr,
    binary: bool,
    token: &str,
    reference: &serde_json::Value,
    terminal: &Pane,
    session: &yinz_integration_tests::TestSession,
) {
    use serde_json::json;
    use tungstenite::{client::IntoClientRequest, Message};
    let query = if binary { "?output=binary-v1" } else { "" };
    let mut request = format!("ws://{addr}/api/agent/term/socket{query}")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", format!("http://{addr}").parse().unwrap());
    let stream = std::net::TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(30)))
        .unwrap();
    let (mut socket, response) = tungstenite::client::client(request, stream).unwrap();
    assert_eq!(response.status(), 101);
    let hello = json!({"token": token, "agent": reference});
    socket.send(Message::text(hello.to_string())).unwrap();
    let next = |socket: &mut tungstenite::WebSocket<std::net::TcpStream>| loop {
        match socket.read().unwrap() {
            Message::Ping(_) | Message::Pong(_) => continue,
            message => return message,
        }
    };
    let next_frame = |socket: &mut _, first: bool| {
        let (frame, data) = match next(socket) {
            Message::Text(text) if !binary => {
                let frame: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
                let data = base64::Engine::decode(
                    &base64::engine::general_purpose::STANDARD,
                    frame["terminal"]["data"].as_str().unwrap(),
                )
                .unwrap();
                (frame, data)
            },
            Message::Binary(bytes) if binary => {
                assert!(bytes.len() <= 4 * 1024 * 1024);
                let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
                assert!(len <= 1024);
                let (header, data) = bytes[4..].split_at(len);
                let frame: serde_json::Value = serde_json::from_slice(header).unwrap();
                assert!(frame["terminal"].get("data").is_none());
                (frame, data.to_vec())
            },
            other => panic!("unexpected terminal socket message: {other:?}"),
        };
        assert_eq!(frame["type"], "frame", "{frame}");
        // The builtin plugin grants input on admission only.
        if first {
            assert_eq!(frame["input"], true);
            assert_eq!(frame["terminal"]["snapshot_continues"], true);
        } else {
            assert!(frame.get("input").is_none());
        }
        assert_eq!(frame["terminal"]["snapshot"], first);
        (frame, data)
    };
    let mut snapshot = Vec::new();
    loop {
        let (frame, data) = next_frame(&mut socket, snapshot.is_empty());
        snapshot.extend(data);
        if frame["terminal"]["snapshot_continues"] == false {
            break;
        }
    }
    assert!(String::from_utf8(snapshot)
        .unwrap()
        .contains("WEB MULTIPART COMPLETE"));
    let (_, mut streamed) = next_frame(&mut socket, false);
    // Use distinct markers so the first connection's output cannot satisfy the second.
    let marker = if binary {
        "STREAMED BINARY UPDATE"
    } else {
        "STREAMED TEXT UPDATE"
    };
    let update = format!("{marker}\r\n");
    terminal.output(update.as_bytes());
    session.wait_until("streamed terminal update", |s| s.contains(marker));
    while !streamed
        .windows(update.len())
        .any(|window| window == update.as_bytes())
    {
        let (_, data) = next_frame(&mut socket, false);
        streamed.extend(data);
    }
    // The pane runs a shell rather than the agent, so the guarded write is refused and the
    // socket reports why before closing.
    let input = json!({"type": "input", "data": "eA=="});
    socket.send(Message::text(input.to_string())).unwrap();
    let Message::Text(text) = next(&mut socket) else {
        panic!("expected JSON text for the input error");
    };
    let error: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
    assert_eq!(
        (&error["type"], &error["source"], &error["outcome"]),
        (
            &json!("error"),
            &json!("input"),
            &json!("status_unavailable")
        ),
        "{error}"
    );
    let close = loop {
        match socket.read() {
            Ok(Message::Close(frame)) => break frame.map(|frame| u16::from(frame.code)),
            Ok(_) => continue,
            Err(error) => panic!("terminal socket ended without a close: {error}"),
        }
    };
    assert_eq!(close, Some(4500));
    assert!(terminal.stdin_bytes().is_empty());
}

#[test]
fn web_builtin_production_http() {
    use serde_json::json;
    // The server is the real `yinz` binary, so the builtin yinz:web plugin runs from its verified
    // executable. The listener, authentication, plugin host, PTYs and the frontend installed from
    // this checkout are the production paths. Only the shell in the pane is scripted.
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let checkout = tempfile::tempdir().unwrap();
    // Each component stays within filesystem limits. Percent encoding expands
    // each to 480 bytes, exceeding the previous query budget in total.
    let component = "é".repeat(80);
    let nested = [component.as_str(); 5].join("/");
    std::fs::create_dir_all(checkout.path().join(&nested)).unwrap();
    let preview_path = format!("{nested}/notes.txt");
    std::fs::write(checkout.path().join(&preview_path), "Preview text").unwrap();
    let run = seed_run(
        dir.path(),
        "retained-session",
        1,
        Some(checkout.path()),
        "Native web retained conversation",
    );
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&panes.script());
    let terminal = panes.shell();
    let addr = records.serving(session.session_name());

    // Frozen pages, waiting on published content rather than publication counts.
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    wait_public(addr, "/login", r#"id="login-form""#);
    let app = fetch(addr, "GET", "/", "");
    assert_page(&app);
    let page = app.text();
    assert!(
        page.contains(r#"<script src="/static/app.js" type="module"></script>"#),
        "{page}"
    );
    assert!(
        page.contains(r#"href="/static/manifest.webmanifest""#),
        "{page}"
    );
    assert!(page.contains(r#"href="/static/app.css""#), "{page}");
    assert_bootstrap(page);
    let login_page = fetch(addr, "GET", "/login", "");
    assert_page(&login_page);
    let login_html = login_page.text();
    for (path, html) in [("/", page), ("/login", login_html)] {
        assert!(
            !html.contains("apple-mobile-web-app-status-bar-style"),
            "{path} should let iOS choose the default status bar style"
        );
    }
    for id in [
        "login-form",
        "password",
        "label",
        "remember",
        "login-submit",
        "login-status",
    ] {
        assert!(
            login_html.contains(&format!(r#"id="{id}""#)),
            "{id}: {login_html}"
        );
    }
    assert!(login_html.contains(r#"autocomplete="current-password""#));
    assert!(login_html.contains(r#"<script src="/static/login.js" type="module"></script>"#));
    assert_bootstrap(login_html);
    let head = fetch(addr, "HEAD", "/", "");
    assert_eq!(head.status, 200, "{head}");
    assert!(head.body.is_empty(), "{head}");
    assert_eq!(
        head.header("content-length"),
        Some(app.body.len().to_string().as_str())
    );

    // Assets: the whole local module graph, styles, manifest and icons.
    let modules = fetch_module_graph(addr, &["/static/app.js", "/static/login.js"]);
    for expected in [
        "/static/api.js",
        "/static/views/ui.js",
        "/static/vendor/preact.module.js",
    ] {
        assert!(
            modules.iter().any(|m| m == expected),
            "{expected}: {modules:?}"
        );
    }
    let css = fetch(addr, "GET", "/static/app.css", "");
    assert_eq!(css.status, 200, "{css}");
    assert_eq!(css.header("content-type"), Some("text/css; charset=utf-8"));
    let etag = css.header("etag").expect("asset etag").to_owned();
    assert!(
        etag.starts_with('"') && etag.ends_with('"'),
        "strong {etag}"
    );
    let cached = fetch(
        addr,
        "GET",
        "/static/app.css",
        &format!("If-None-Match: {etag}\r\n"),
    );
    assert_eq!(cached.status, 304, "{cached}");
    assert!(cached.body.is_empty());
    let manifest = fetch(addr, "GET", "/static/manifest.webmanifest", "");
    assert_eq!(manifest.status, 200, "{manifest}");
    assert_eq!(
        manifest.header("content-type"),
        Some("application/manifest+json")
    );
    let icons = manifest.json()["icons"].as_array().unwrap().clone();
    assert!(!icons.is_empty());
    for icon in &icons {
        let src = icon["src"].as_str().unwrap();
        let reply = fetch(addr, "GET", src, "");
        assert_eq!(reply.status, 200, "{src}");
        assert_eq!(reply.header("content-type"), icon["type"].as_str(), "{src}");
    }
    for (path, kind, magic) in [
        ("/static/icon.svg", "image/svg+xml", &b"<svg"[..]),
        ("/static/icon-192.png", "image/png", &b"\x89PNG"[..]),
        ("/static/icon-512.png", "image/png", &b"\x89PNG"[..]),
    ] {
        let reply = fetch(addr, "GET", path, "");
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.header("content-type"), Some(kind), "{path}");
        assert!(
            reply
                .body
                .windows(magic.len())
                .take(256)
                .any(|w| w == magic),
            "{path}"
        );
    }

    // Native authentication, then the plugin routes' failure contract.
    assert_eq!(
        call(addr, "GET", "/api/agents", None, "").error_code(401),
        "unauthenticated"
    );
    let token = login(addr);
    for path in ["/", "/login"] {
        let published = fetch(addr, "GET", path, "");
        assert!(!published.text().contains("integration password"), "{path}");
        assert!(!published.text().contains(&token), "{path}");
        assert!(!published.text().contains("yzw1_"), "{path}");
    }
    assert!(call_ok(addr, "GET", "/api/session", &token, "")["session"]["id"].is_string());
    let preview_body = json!({"run": run.id, "path": preview_path}).to_string();
    assert_eq!(
        call(addr, "POST", "/api/file", None, &preview_body).error_code(401),
        "unauthenticated"
    );
    assert_eq!(
        call_ok(addr, "POST", "/api/file", &token, &preview_body),
        json!({"text": "Preview text", "truncated": false})
    );
    for body in [
        json!({"run": run.id}),
        json!({"run": run.id, "path": "é".repeat(2049)}),
    ] {
        assert_eq!(
            call(addr, "POST", "/api/file", Some(&token), &body.to_string()).error_code(400),
            "invalid"
        );
    }
    let empty = call_ok(addr, "GET", "/api/agents", &token, "");
    assert_eq!(empty["session"], session.session_name());
    assert!(empty["agents"].is_array(), "{empty}");
    assert_eq!(
        call_ok(addr, "GET", "/api/prompts?query=retained", &token, ""),
        json!({"prompts": [], "more": false})
    );
    // The archive's first entry is a reply, and only prompts are served by id.
    assert_eq!(
        call(addr, "GET", "/api/prompts/text?id=1", Some(&token), "").error_code(404),
        "not_found"
    );
    let head = call(addr, "HEAD", "/api/agents", Some(&token), "");
    assert_eq!(head.status, 200, "{head}");
    assert!(head.body.is_empty(), "{head}");
    assert_eq!(
        call(addr, "GET", "/api/nope", Some(&token), "").error_code(404),
        "not_found"
    );
    assert_eq!(
        call(addr, "GET", "/api/agent/prompt", Some(&token), "").error_code(405),
        "method_not_allowed"
    );
    for path in [
        "/api/history",
        "/api/agents?unknown=1",
        "/api/event?run=x&revision=0",
    ] {
        assert_eq!(
            call(addr, "GET", path, Some(&token), "").error_code(400),
            "invalid",
            "{path}"
        );
    }

    // A live agent identity through the real report IPC, on a fake terminal.
    report_codex_session_start(&session, terminal.terminal_id());
    terminal.output(b"WEB BUILTIN SCREEN CONTENT\r\n");
    session.wait_until("builtin agent screen content", |s| {
        s.contains("WEB BUILTIN SCREEN CONTENT")
    });
    let list = call_ok(addr, "GET", "/api/agents", &token, "");
    let rows = list["agents"].as_array().unwrap();
    assert!(rows.iter().all(|row| row["html"].is_string()), "{list}");
    let agent = rows
        .iter()
        .find(|a| a["ref"]["session_id"] == "web-native")
        .unwrap_or_else(|| panic!("{list}"));
    assert!(
        agent["html"].as_str().unwrap().contains("agent-row"),
        "{agent}"
    );
    assert!(agent.get("plugin_cards").is_none());
    assert_eq!(agent["model"], "gpt-5");
    assert_eq!(agent["effort"], "high");
    assert!(agent["html"]
        .as_str()
        .unwrap()
        .contains("codex · gpt-5 · high"));
    let reference = agent["ref"].clone();
    let agent_id = agent["id"].as_str().unwrap().to_owned();
    assert_eq!(agent["tab_group_session"], session.session_name());
    assert_eq!(
        agent["tab_group"],
        json!({"id":0,"name":"Default"}),
        "{agent}"
    );

    let (exit, output) = session.run_actions_reporting(vec![Action::RenameTabGroup {
        id: 0,
        name: "Release Review".into(),
    }]);
    assert_eq!(exit, 0, "{output}");
    let renamed = call_ok(addr, "GET", "/api/agents", &token, "");
    let agent = renamed["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == agent_id)
        .unwrap_or_else(|| panic!("{renamed}"));
    assert_eq!(agent["tab_group_session"], session.session_name());
    assert_eq!(
        agent["tab_group"],
        json!({"id":0,"name":"Release Review"}),
        "{agent}"
    );
    assert_eq!(agent["ref"], reference);
    assert!(agent.get("detail_id").is_none(), "{agent}");

    let history = call_ok(
        addr,
        "GET",
        &query(
            "/api/history",
            &[("run", &run.id), ("agent", &agent_id), ("tz", "UTC")],
        ),
        &token,
        "",
    );
    // The fixture run is the live agent's run, so history stays bound to it.
    assert_eq!(history["retargeted"], false, "{history}");
    assert_eq!(history["live"]["ref"], reference, "{history}");
    for key in ["header_html", "details_html"] {
        let html = history[key].as_str().unwrap();
        assert!(html.contains("gpt-5") && html.contains("high"), "{html}");
    }
    assert!(history["live"].get("tab_group").is_none(), "{history}");
    assert!(
        history["live"].get("tab_group_session").is_none(),
        "{history}"
    );
    assert!(history["live"].get("detail_id").is_none(), "{history}");
    let unknown_peer = format!("peer-detail:{}", "0".repeat(64));
    let unbound = call_ok(
        addr,
        "GET",
        &query(
            "/api/history",
            &[("run", &run.id), ("agent", &unknown_peer)],
        ),
        &token,
        "",
    );
    assert_eq!(unbound["run"], run.id, "{unbound}");
    assert_eq!(unbound["agent_gone"], true, "{unbound}");
    assert!(unbound["live"].is_null(), "{unbound}");
    assert_eq!(
        unbound["events"][0]["markdown"],
        "Native web retained conversation"
    );
    let unavailable = call(
        addr,
        "GET",
        &query("/api/usage", &[("agent", &unknown_peer)]),
        Some(&token),
        "",
    );
    assert_eq!(unavailable.error_code(404), "not_found");

    let event = &history["events"][0];
    assert_eq!(
        event["markdown"], "Native web retained conversation",
        "{history}"
    );
    assert!(event["html"]
        .as_str()
        .unwrap()
        .contains("Native web retained conversation"));
    assert!(
        history["header_html"]
            .as_str()
            .unwrap()
            .contains("agent-header"),
        "{history}"
    );
    assert!(history["details_html"]
        .as_str()
        .unwrap()
        .contains(r#"class="details""#));
    assert!(history["navigation"].is_object(), "{history}");
    assert_eq!(history["previous_run"], "previous");
    let reader = call_ok(
        addr,
        "GET",
        &query(
            "/api/event",
            &[("run", &run.id), ("revision", "1"), ("tz", "UTC")],
        ),
        &token,
        "",
    );
    assert!(
        reader["html"]
            .as_str()
            .unwrap()
            .contains("Native web retained conversation"),
        "{reader}"
    );

    let screen = call_ok(
        addr,
        "POST",
        "/api/agent/screen",
        &token,
        &json!({"agent": reference}).to_string(),
    );
    assert_eq!(screen["response"]["outcome"], "ok", "{screen}");
    let screen_html = screen["html"].as_str().unwrap();
    assert!(
        screen_html.starts_with(r#"<pre class="screen">"#),
        "{screen_html}"
    );
    assert!(screen_html.contains("WEB BUILTIN SCREEN CONTENT"));

    let frame = call_ok(
        addr,
        "POST",
        "/api/agent/term",
        &token,
        &json!({"agent": reference}).to_string(),
    );
    let frame = &frame["response"]["terminal"];
    assert_eq!(frame["snapshot"], true, "{frame}");
    let bytes = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        frame["data"].as_str().unwrap(),
    )
    .unwrap();
    assert!(String::from_utf8(bytes)
        .unwrap()
        .contains("WEB BUILTIN SCREEN CONTENT"));
    let update = b"\x1b[32mLIVE TERM UPDATE\x1b[0m\r\n";
    terminal.output(update);
    session.wait_until("live terminal update", |s| s.contains("LIVE TERM UPDATE"));
    let next = call_ok(
        addr,
        "POST",
        "/api/agent/term",
        &token,
        &json!({"agent": reference, "after": frame["cursor"]}).to_string(),
    );
    assert_eq!(next["response"]["terminal"]["snapshot"], false, "{next}");

    let bytes = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        next["response"]["terminal"]["data"].as_str().unwrap(),
    )
    .unwrap();
    assert!(bytes.windows(update.len()).any(|window| window == update));

    // Exercise the full native → plugin → HTTP response path at the maximum part size.
    let pair = "\x1b[38;2;123;145;167mA\x1b[38;2;201;211;221mB";
    let row = format!("{}\r\n", pair.repeat(40));
    let marker = "WEB MULTIPART COMPLETE";
    terminal.output(format!("{}{marker}", row.repeat(200)).as_bytes());
    session.wait_until("styled terminal output consumed", |s| s.contains(marker));
    let mut body = json!({"agent": reference});
    let mut snapshot = Vec::new();
    loop {
        let reply = call(
            addr,
            "POST",
            "/api/agent/term",
            Some(&token),
            &body.to_string(),
        );
        assert_eq!(reply.status, 200, "{reply}");
        assert!(reply.body.len() <= yinz_types::web::MAX_RESPONSE_BODY);
        let frame = &reply.json()["response"]["terminal"];
        assert_eq!(frame["snapshot"], snapshot.is_empty());
        let part = base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            frame["data"].as_str().unwrap(),
        )
        .unwrap();
        if snapshot.is_empty() {
            assert_eq!(frame["snapshot_continues"], true);
        }
        snapshot.extend(part);
        if frame["snapshot_continues"] == false {
            break;
        }
        assert_ne!(body["after"], frame["cursor"]);
        body["after"] = frame["cursor"].clone();
    }
    assert!(String::from_utf8(snapshot).unwrap().contains(marker));

    for binary in [false, true] {
        terminal_socket_streams_the_builtin_terminal(
            addr, binary, &token, &reference, &terminal, &session,
        );
    }

    let input = call_ok(
        addr,
        "POST",
        "/api/agent/term/input",
        &token,
        &json!({"agent": reference, "data": "eA=="}).to_string(),
    );
    assert_eq!(
        input["response"]["outcome"], "status_unavailable",
        "{input}"
    );

    for data in [
        json!({"bare_key": "Enter", "key_modifiers": ["Shift"]}),
        json!({"mouse": "G1tNICEh"}),
    ] {
        let input = call_ok(
            addr,
            "POST",
            "/api/agent/term/input",
            &token,
            &json!({"agent": reference, "data": data}).to_string(),
        );
        assert_eq!(
            input["response"]["outcome"], "status_unavailable",
            "{input}"
        );
    }
    let invalid_key = json!({"bare_key": {"F": 0}, "key_modifiers": []});
    let invalid = call(
        addr,
        "POST",
        "/api/agent/term/input",
        Some(&token),
        &json!({"agent": reference, "data": invalid_key}).to_string(),
    );
    assert_eq!(invalid.error_code(400), "invalid");

    // Guarded keys need a verifiable live agent process. The pane runs a plain shell, so native preserves a non-success outcome inside HTTP 200
    // and sends nothing; the client reads response.outcome, never the status alone.
    let keys = call_ok(
        addr,
        "POST",
        "/api/agent/keys",
        &token,
        &json!({"agent": reference, "keys": ["y"]}).to_string(),
    );
    assert_eq!(keys["response"]["outcome"], "status_unavailable", "{keys}");
    assert!(keys["response"]["message"]
        .as_str()
        .unwrap()
        .contains("cannot verify a live agent process"));
    assert!(terminal.stdin_bytes().is_empty());

    let receipt = call_ok(
        addr,
        "POST",
        "/api/agent/submission-status",
        &token,
        &json!({"agent": reference, "submission_id": "unknown"}).to_string(),
    );
    assert_eq!(receipt["response"]["outcome"], "status_unavailable");
    assert_eq!(receipt["response"]["submission_id"], "unknown");
    assert!(terminal.stdin_bytes().is_empty());

    // Discarding a claim native does not hold is a 200 outcome and sends no input.
    let discard = call_ok(
        addr,
        "POST",
        "/api/agent/discard-submission",
        &token,
        &json!({"agent": reference, "submission_id": "unknown"}).to_string(),
    );
    assert_eq!(
        discard["response"]["outcome"], "status_unavailable",
        "{discard}"
    );
    assert_eq!(discard["response"]["submission_id"], "unknown");
    assert!(terminal.stdin_bytes().is_empty());

    // Native rejects a stale identity before any delivery: HTTP 409, not a 200 outcome.
    let mut stale = reference.clone();
    stale["session_id"] = json!("web-stale");
    let prompt = call(
        addr,
        "POST",
        "/api/agent/prompt",
        Some(&token),
        &json!({"agent": stale, "submission_id": "web-stale-1", "text": "STALE PROMPT"})
            .to_string(),
    );
    assert_eq!(prompt.error_code(409), "target_changed");
    assert_eq!(
        prompt.json()["error"]["message"],
        "Agent disappeared or changed identity"
    );
    assert!(!String::from_utf8_lossy(&terminal.stdin_bytes()).contains("STALE PROMPT"));

    // The harness client is attached, so native focus succeeds; once detached, it reports that
    // no terminal is attached.
    let focus = json!({"agent": reference}).to_string();
    assert_eq!(
        call_ok(addr, "POST", "/api/agent/focus", &token, &focus),
        json!({"ok": true})
    );
    session.detach_main_client();
    let detached = call(addr, "POST", "/api/agent/focus", Some(&token), &focus);
    assert_eq!(detached.error_code(409), "unavailable");
    assert_eq!(detached.json()["error"]["message"], "No terminal attached");

    // Logout revokes the bearer; the client recovers by signing in again.
    let logout = call(addr, "POST", "/api/logout", Some(&token), "{}");
    assert_eq!(logout.status, 204, "{logout}");
    assert!(logout.body.is_empty());
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").error_code(401),
        "unauthenticated"
    );
    let token = login(addr);
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").status,
        200
    );
    session.quit();
    records.empty();
}

fn launch_receipt(
    session: &yinz_integration_tests::TestSession,
    id: &str,
) -> yinz_types::agent::launch::LaunchReceipt {
    use yinz_ipc::ipc::{ClientToServerMsg, IpcRecv, IpcSenderWithContext, ServerToClientMsg};
    use yinz_types::agent::control::AgentRequest;

    let path = yinz_integration_tests::test_env::paths()
        .socket_dir()
        .join(session.session_name());
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(
        yinz_ipc::consts::ipc_connect(&path).unwrap(),
    );
    let mut receiver = sender.get_receiver::<ServerToClientMsg>().unwrap();
    receiver.set_recv_timeout(Some(default_timeout())).unwrap();
    sender
        .send_client_msg(ClientToServerMsg::AgentControl(
            AgentRequest::LaunchStatus {
                launch_id: id.to_owned(),
            },
        ))
        .unwrap();
    loop {
        match receiver.recv_server_msg() {
            IpcRecv::Msg(ServerToClientMsg::AgentControl(response), _) => {
                return response.launch.unwrap()
            },
            IpcRecv::Msg(_, _) => continue,
            _ => panic!("launch-status reply missing for {id}"),
        }
    }
}

// Pause Git after admission so the tab closes while preparation owns a real checkout.
fn close_reserved_web_tab_during_checkout(
    session: &yinz_integration_tests::TestSession,
    addr: SocketAddr,
    token: &str,
    root: &Path,
    id: &str,
    group: u32,
) {
    use yinz_types::agent::launch::{LaunchOutcome, LaunchPhase, LaunchReason};

    let hooks = root.join(".git/hooks");
    let release = hooks.join("release-checkout");
    nix::unistd::mkfifo(&release, nix::sys::stat::Mode::S_IRWXU).unwrap();
    yinz_test_support::write_warm_script(
        &hooks.join("post-checkout"),
        r#"cd "$(dirname "$0")" || exit 1
[ -e checkout-entered ] && exit 0
: > checkout-entered
IFS= read -r line < release-checkout"#,
    );
    let body = serde_json::json!({"submission_id":id, "kind":"codex", "group":group,
        "project":"web-project", "checkout":{"type":"new","branch":"interrupted"}})
    .to_string();
    let launch = || call(addr, "POST", "/api/agent/launch", Some(token), &body);
    let response = std::thread::scope(|scope| {
        // Release Git even if an assertion fails before the HTTP worker joins.
        struct Release(std::fs::File);
        impl Drop for Release {
            fn drop(&mut self) {
                let _ = self.0.write_all(b"continue\n");
            }
        }
        let gate = Release(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(release)
                .unwrap(),
        );
        let worker = scope.spawn(launch);
        wait_http("Git checkout hook entered", || {
            hooks.join("checkout-entered").exists()
        });
        let pending = launch_receipt(session, id);
        assert_eq!(pending.phase, LaunchPhase::Prepares);
        let tab = pending.resources.slot.unwrap().tab_id;
        assert_eq!(
            session
                .run_actions_reporting(vec![Action::CloseTabById { id: tab }])
                .0,
            0
        );
        drop(gate);
        worker.join().unwrap()
    });
    assert_eq!(response.error_code(502), "launch_failed");
    let cancelled = launch_receipt(session, id);
    assert_eq!(cancelled.outcome, LaunchOutcome::Cancelled);
    assert_eq!(cancelled.reason, Some(LaunchReason::DestinationClosed));
    assert_eq!(
        cancelled.resources.checkout.unwrap().cwd,
        Some(root.join("branches/interrupted"))
    );
    assert_eq!(launch().error_code(502), "launch_failed");
    assert!(!root.join("branches/interrupted-2").exists());
}

#[test]
fn web_builtin_manage_agent_routes() {
    use agent_proto::{projects, store};
    use serde_json::{json, Value};
    use yinz_cli::args::CliAction;
    use yinz_integration_tests::test_env::write_git_repository;

    let root = write_git_repository("web-launch", "trunk")
        .canonicalize()
        .unwrap();
    let detached = root.join("side");
    let unrelated = write_git_repository("unregistered-source", "main")
        .canonicalize()
        .unwrap();
    let panes = Panes::install(&[&root, &unrelated]);
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(&root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["worktree", "add", "--detach", detached.to_str().unwrap()]);
    let dir = private_data();
    set(dir.path());
    let mut project = projects::validate("web-project", root.to_str().unwrap()).unwrap();
    project.worktree_dir = Some("branches".into());
    let data = yinz_storage::data_access::DataAccess::sqlite(dir.path());
    data.plugin_data()
        .define_entity(store::SHARED, "test", &store::project_def(), false)
        .unwrap();
    data.plugin_data()
        .apply(store::SHARED, &[projects::to_mutation(&project)])
        .unwrap();
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&panes.script());
    panes.shell();
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    let token = login(addr);
    let choices = call_ok(
        addr,
        "GET",
        "/api/agent/launch-choices?project=web-project",
        &token,
        "",
    );
    assert!(choices["providers"]
        .as_array()
        .unwrap()
        .contains(&json!("codex")));
    assert!(choices["projects"]
        .as_array()
        .unwrap()
        .contains(&json!("web-project")));
    assert!(choices["worktrees"]
        .as_array()
        .unwrap()
        .contains(&json!({"path": detached, "branch": null})));
    assert_eq!(choices["session"], session.session_name());
    let instance = choices["server_instance"].as_str().unwrap();
    let launch = |id: &str, checkout| {
        json!({"submission_id":format!("{instance}.{id}"),"kind":"codex","project":"web-project","checkout":checkout}).to_string()
    };
    let closed = json!({"submission_id":format!("{instance}.closed"), "kind":"codex",
        "project":"web-project", "checkout":{"type":"existing","path":detached}, "group":u32::MAX})
    .to_string();
    for _ in 0..2 {
        assert_eq!(
            call(addr, "POST", "/api/agent/launch", Some(&token), &closed).error_code(409),
            "destination_closed"
        );
    }
    assert_eq!(
        launch_receipt(&session, &format!("{instance}.closed")).reason,
        Some(yinz_types::agent::launch::LaunchReason::RequestedGroupClosed)
    );
    let body = launch("first", json!({"type":"existing","path":detached}));
    assert_eq!(
        call(addr, "POST", "/api/agent/launch", None, &body).error_code(401),
        "unauthenticated"
    );
    let launched = call_ok(addr, "POST", "/api/agent/launch", &token, &body);
    let agent = panes.next("codex");
    assert_eq!(
        launched["pane_id"],
        yinz_types::pane_id::PaneId::Terminal(agent.terminal_id()).to_string()
    );
    let run = seed_retained_run(
        dir.path(),
        session.session_name(),
        agent.terminal_id().get(),
    );
    assert_eq!(agent.cwd(), detached);
    assert_eq!(
        git(&[
            "-C",
            detached.to_str().unwrap(),
            "rev-parse",
            "--abbrev-ref",
            "HEAD"
        ])
        .trim(),
        "HEAD"
    );

    git(&["worktree", "remove", detached.to_str().unwrap()]);
    // Recovery reads the original receipt even though the worktree is gone.
    assert_eq!(
        call_ok(addr, "POST", "/api/agent/launch", &token, &body),
        launched
    );
    let missing = launch("missing", json!({"type":"existing","path":detached}));
    assert_eq!(
        call(addr, "POST", "/api/agent/launch", Some(&token), &missing).error_code(400),
        "invalid"
    );
    let new_checkout = json!({"type":"new","branch":"topic"});
    let conflict = launch("first", new_checkout.clone());
    assert_eq!(
        call(addr, "POST", "/api/agent/launch", Some(&token), &conflict).error_code(409),
        "launch_conflict"
    );
    let new_body = launch("second", new_checkout);
    let created = call_ok(addr, "POST", "/api/agent/launch", &token, &new_body);
    assert_eq!(
        call_ok(addr, "POST", "/api/agent/launch", &token, &new_body),
        created
    );
    assert!(!root.join("branches/topic-2").exists());
    let second = panes.next("codex");
    assert_eq!(second.cwd(), root.join("branches/topic"));
    assert_eq!(git(&["rev-parse", "topic"]), git(&["rev-parse", "trunk"]));

    report_codex_session_start(&session, agent.terminal_id());
    let list = || call_ok(addr, "GET", "/api/agents", &token, "");
    // A spawned pane is listed before its SessionStart gives it a usable reference.
    let reported = |pane: &Value, conversation: &str| {
        let mut row = None;
        wait_http(&format!("{pane} to report {conversation}"), || {
            row = list()["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["pane_id"] == *pane && a["ref"]["session_id"] == conversation)
                .cloned();
            row.is_some()
        });
        row.unwrap()
    };
    let row = reported(&launched["pane_id"], "web-native");
    let reference = &row["ref"];
    assert_eq!(row["run"], run.id, "{row}");
    let history = |agent: Option<&str>| {
        let mut params = vec![("run", run.id.as_str())];
        params.extend(agent.map(|id| ("agent", id)));
        call_ok(addr, "GET", &query("/api/history", &params), &token, "")
    };
    let live_history = history(Some(row["id"].as_str().unwrap()));
    assert_eq!(live_history["run"], run.id, "{live_history}");
    assert_eq!(&live_history["live"]["ref"], reference, "{live_history}");
    assert_eq!(live_history["events"][0]["markdown"], run.entries[0].text);
    let target = json!({"agent":reference}).to_string();
    let status = |submission_id: &str, agent: &serde_json::Value| {
        call(
            addr,
            "POST",
            "/api/agent/launch-status",
            Some(&token),
            &json!({"submission_id":submission_id, "agent":agent}).to_string(),
        )
    };
    let launch_id = format!("{instance}.first");
    let verified = status(&launch_id, reference);
    assert_eq!(verified.status, 200);
    assert_eq!(
        verified.json(),
        json!({"session":launched["session"],"pane_id":launched["pane_id"],"agent":reference})
    );
    assert_eq!(
        status("b0a5aea3-c1bf-4ac7-8df0-76127f928c2c.first", reference).error_code(409),
        "target_changed"
    );
    assert_eq!(
        status(&format!("{instance}.second"), reference).error_code(409),
        "target_changed"
    );
    let mut replacement = reference.clone();
    replacement["session_id"] = json!("replacement");
    assert_eq!(
        status(&launch_id, &replacement).error_code(409),
        "target_changed"
    );
    let inventory = call_ok(addr, "POST", "/api/agent/destinations", &token, &target);
    assert_eq!(inventory["current_tab"], row["location"]["tab"]["id"]);
    assert_eq!(inventory["current_group"], 0);
    assert_ne!(
        inventory["current_tab"], 0,
        "launch reused the initial shell tab"
    );
    let moved = call_ok(addr, "POST", "/api/agent/move", &token,
        &json!({"agent":reference,"destination":{"type":"new_group","name":"Review","tab_name":"First"}}).to_string());
    assert_eq!(moved["ok"], true);
    let rows = list();
    let moved = rows["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| &a["ref"] == reference)
        .unwrap();
    assert_eq!(moved["pane_id"], launched["pane_id"]);
    assert_ne!(moved["location"]["group"]["id"], inventory["current_group"]);
    let moved_tab = &moved["location"]["tab"];
    assert_eq!(
        moved_tab["name"],
        format!("[{}] First", agent.terminal_id())
    );
    // Close requires a settled source. The destination inventory lists the tab once
    // its background layout lands, with the same displayed name as the live location.
    wait_http("moved agent tab available for management", || {
        let inventory = call_ok(addr, "POST", "/api/agent/destinations", &token, &target);
        inventory["groups"].as_array().unwrap().iter().any(|group| {
            group["tabs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tab| tab["id"] == moved_tab["id"] && tab["name"] == moved_tab["name"])
        })
    });

    // The terminal still shows the original group. New launches and retries from
    // the web group use a fresh tab per submission in the displayed group.
    let group = &moved["location"]["group"]["id"];
    let mut tabs = vec![moved_tab["id"].clone()];
    for (id, operation) in [("grouped-1", "dupe"), ("grouped-2", "fork")] {
        let mut request = json!({"submission_id":format!("{instance}.{id}"),"kind":"codex",
            "project":"web-project","checkout":{"type":"existing","path":root},"group":group});
        let body = request.to_string();
        let started = call_ok(addr, "POST", "/api/agent/launch", &token, &body);
        assert_eq!(
            call_ok(addr, "POST", "/api/agent/launch", &token, &body),
            started
        );
        let pane = panes.next("codex");
        report_session_start(&session, pane.terminal_id(), "codex", id);
        let row = reported(&started["pane_id"], id);
        assert_eq!(&row["location"]["group"]["id"], group);
        let tab = &row["location"]["tab"]["id"];
        assert!(!tabs.contains(tab));
        tabs.push(tab.clone());
        // The source reported its conversation but only its terminal supplied the cwd.
        let mut source_body =
            json!({"agent":row["ref"], "submission_id":format!("{instance}.{id}-{operation}")});
        if operation == "fork" {
            source_body["kind"] = json!("cursor");
        }
        let child_launch = call_ok(
            addr,
            "POST",
            &format!("/api/agent/{operation}"),
            &token,
            &source_body.to_string(),
        );
        let child = panes.next(if operation == "fork" {
            "cursor-agent"
        } else {
            "codex"
        });
        assert_eq!(child.cwd(), root);
        assert_eq!(
            child_launch["pane_id"],
            format!("terminal_{}", child.terminal_id())
        );
        let (code, panes) = session.run_cli_action_reporting(CliAction::ListPanes {
            tab: true,
            command: false,
            state: false,
            geometry: false,
            all: true,
            json: true,
        });
        assert_eq!(code, 0, "{panes}");
        let panes: Vec<Value> = serde_json::from_str(&panes).unwrap();
        let child = panes
            .iter()
            .find(|pane| pane["is_plugin"] == false && pane["id"] == child.terminal_id().get())
            .unwrap();
        assert_eq!(&child["tab_id"], tab);
        request["group"] = inventory["current_group"].clone();
        assert_eq!(
            call(
                addr,
                "POST",
                "/api/agent/launch",
                Some(&token),
                &request.to_string()
            )
            .error_code(409),
            "launch_conflict"
        );
    }

    let non_git = tempfile::tempdir().unwrap();
    let worktree = non_git.path().join("worktree");
    assert!(std::process::Command::new("git")
        .current_dir(&unrelated)
        .args(["worktree", "add", "--detach"])
        .arg(&worktree)
        .status()
        .unwrap()
        .success());
    let mut recovered = Vec::new();
    for (op, kind, cwd) in [
        ("dupe", "codex", worktree.as_path()),
        ("fork", "cursor", non_git.path()),
    ] {
        report_session_start_in(
            &session,
            agent.terminal_id(),
            "codex",
            "web-native",
            Some(cwd),
        );
        let endpoint = format!("/api/agent/{op}");
        let mut request = json!({"agent":reference, "submission_id":format!("{instance}.{op}")});
        if op == "fork" {
            request["kind"] = json!(kind);
        }
        let body = request.to_string();
        assert_eq!(
            call(addr, "POST", &endpoint, None, &body).error_code(401),
            "unauthenticated"
        );
        let reply = call_ok(addr, "POST", &endpoint, &token, &body);
        assert_eq!(reply["kind"], kind);
        let pane = panes.next(if kind == "cursor" {
            "cursor-agent"
        } else {
            kind
        });
        assert_eq!(pane.cwd(), cwd.canonicalize().unwrap());
        report_session_start(&session, pane.terminal_id(), kind, op);
        let child = reported(&reply["pane_id"], op);
        assert_eq!(&child["location"]["group"]["id"], group);
        assert_eq!(child["location"]["tab"]["id"], moved_tab["id"]);
        if op == "fork" {
            request["kind"] = json!("claude");
            assert_eq!(
                call(addr, "POST", &endpoint, Some(&token), &request.to_string()).error_code(409),
                "launch_conflict"
            );
        } else {
            let fork = json!({"agent":reference, "submission_id":request["submission_id"], "kind":"cursor"});
            assert_eq!(
                call(
                    addr,
                    "POST",
                    "/api/agent/fork",
                    Some(&token),
                    &fork.to_string()
                )
                .error_code(409),
                "launch_conflict"
            );
        }
        // A fork from its own provider is invalid before its ID is compared, so the cursor
        // child keeps the claude request above.
        request["agent"] = child["ref"].clone();
        assert_eq!(
            call(addr, "POST", &endpoint, Some(&token), &request.to_string()).error_code(409),
            "launch_conflict"
        );
        recovered.push((endpoint, body, reply));
    }
    report_session_start_in(
        &session,
        agent.terminal_id(),
        "codex",
        "web-native",
        Some(&root.join("gone")),
    );
    assert_eq!(
        call(
            addr,
            "POST",
            "/api/agent/dupe",
            Some(&token),
            &json!({"agent":reference,"submission_id":format!("{instance}.gone")}).to_string()
        )
        .error_code(400),
        "invalid"
    );

    close_reserved_web_tab_during_checkout(
        &session,
        addr,
        &token,
        &root,
        &format!("{instance}.closed-tab"),
        serde_json::from_value(group.clone()).unwrap(),
    );

    let closed = call_ok(addr, "POST", "/api/agent/close", &token, &target);
    assert_eq!(
        closed,
        json!({"ok":true,"session":session.session_name(),"group":group})
    );
    assert!(list()["agents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["current_session"] != true || a["pane_id"] != launched["pane_id"]));
    assert_eq!(
        call(addr, "POST", "/api/agent/close", Some(&token), &target).error_code(409),
        "target_changed"
    );
    for operation in ["dupe", "fork"] {
        let endpoint = format!("/api/agent/{operation}");
        let mut body =
            json!({"agent":reference,"submission_id":format!("{instance}.stale-{operation}")});
        if operation == "fork" {
            body["kind"] = json!("cursor");
        }
        for _ in 0..2 {
            assert_eq!(
                call(addr, "POST", &endpoint, Some(&token), &body.to_string()).error_code(409),
                "target_changed"
            );
        }
    }
    for (endpoint, body, reply) in recovered {
        assert_eq!(call_ok(addr, "POST", &endpoint, &token, &body), reply);
    }
    // The launch sequence uses the first viewer's request budget.
    let archived = call_ok(
        addr,
        "GET",
        &query("/api/history", &[("run", &run.id)]),
        &login(addr),
        "",
    );
    assert_eq!(archived["run"], run.id, "{archived}");
    assert_eq!(archived["events"][0]["markdown"], run.entries[0].text);
    session.quit();
}

#[test]
fn web_builtin_rejected_checkout_starts_nothing_and_a_corrected_launch_starts_one() {
    use agent_proto::{projects, store};
    use serde_json::json;

    let root = yinz_integration_tests::test_env::write_git_repository("web-rejected", "main")
        .canonicalize()
        .unwrap();
    let panes = Panes::install(&[&root]);
    let dir = private_data();
    set(dir.path());
    let mut project = projects::validate("web-project", root.to_str().unwrap()).unwrap();
    project.worktree_dir = Some("branches".into());
    let data = yinz_storage::data_access::DataAccess::sqlite(dir.path());
    data.plugin_data()
        .define_entity(store::SHARED, "test", &store::project_def(), false)
        .unwrap();
    data.plugin_data()
        .apply(store::SHARED, &[projects::to_mutation(&project)])
        .unwrap();
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&panes.script());
    let shell = panes.shell();
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    let token = login(addr);
    let choices = call_ok(addr, "GET", "/api/agent/launch-choices", &token, "");
    let instance = choices["server_instance"].as_str().unwrap();
    let launch = |id: &str, branch: &str| {
        let body = json!({"submission_id":format!("{instance}.{id}"), "kind":"codex",
            "project":"web-project", "checkout":{"type":"new","branch":branch}});
        call(
            addr,
            "POST",
            "/api/agent/launch",
            Some(&token),
            &body.to_string(),
        )
    };
    let terminals = || {
        let (code, listed) =
            session.run_cli_action_reporting(yinz_cli::args::CliAction::ListPanes {
                tab: false,
                command: false,
                state: false,
                geometry: false,
                all: true,
                json: true,
            });
        assert_eq!(code, 0, "{listed}");
        serde_json::from_str::<Vec<serde_json::Value>>(&listed)
            .unwrap()
            .into_iter()
            .filter(|pane| pane["is_plugin"] == false)
            .map(|pane| pane["id"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    let shell = u64::from(shell.terminal_id().get());

    // Git cannot create main/topic while the branch main exists.
    let first = launch("rejected", "main/topic");
    assert_eq!(first.error_code(409), "launch_rejected");
    let rejected = first.json();
    let message = rejected["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("No agent was started: git could not create the worktree: ")
            && message.contains("refs/heads/main"),
        "{message}"
    );
    // Nothing is left to inspect, so the message must not ask for it before a retry.
    assert!(
        !message.contains("inspect") && !message.contains("tab"),
        "{message}"
    );
    let replay = launch("rejected", "main/topic");
    assert_eq!(replay.error_code(409), "launch_rejected");
    assert_eq!(
        replay.json()["error"]["message"],
        "No agent was started: preparing the checkout failed. \
         Check the branch and worktree, then start again."
    );
    assert_eq!(terminals(), [shell]);

    let started = launch("corrected", "topic");
    assert_eq!(started.status, 200, "{started}");
    let agent = panes.next("codex");
    assert_eq!(agent.cwd(), root.join("branches/topic"));
    assert_eq!(launch("corrected", "topic").json(), started.json());
    let mut listed = terminals();
    listed.sort_unstable();
    assert_eq!(listed, [shell, u64::from(agent.terminal_id().get())]);

    // A failing checkout hook leaves a worktree behind. The rejection names it, and choosing it
    // starts the agent there.
    let hook = root.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    yinz_test_support::write_warm_script(&hook, "echo 'fixture hook refused' >&2\nexit 1");
    let kept = launch("hook", "kept");
    assert_eq!(kept.error_code(409), "launch_rejected");
    let rejected = kept.json();
    let message = rejected["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(
            "No agent was started, but worktree kept was kept: choose it under Worktree to use it. "
        ) && message.contains("fixture hook refused"),
        "{message}"
    );
    let choices = call_ok(
        addr,
        "GET",
        "/api/agent/launch-choices?project=web-project",
        &token,
        "",
    );
    let path = choices["worktrees"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tree| tree["branch"] == "kept")
        .unwrap_or_else(|| panic!("{choices}"))["path"]
        .clone();
    let body = json!({"submission_id":format!("{instance}.chosen"), "kind":"codex",
        "project":"web-project", "checkout":{"type":"existing","path":path}});
    let chosen = call(
        addr,
        "POST",
        "/api/agent/launch",
        Some(&token),
        &body.to_string(),
    );
    assert_eq!(chosen.status, 200, "{chosen}");
    assert_eq!(panes.next("codex").cwd(), root.join("branches/kept"));
    panes.assert_none_unclaimed();
    session.quit();
    records.empty();
}

/// A request runs under the actor of an attached terminal, but its answer goes to a browser. A
/// checkout hook holds a launch across the detach of the only terminal client.
#[test]
fn web_builtin_answers_a_launch_after_the_only_client_detaches() {
    use agent_proto::{projects, store};
    use serde_json::json;

    let root = yinz_integration_tests::test_env::write_git_repository("web-detached", "main")
        .canonicalize()
        .unwrap();
    let panes = Panes::install(&[&root]);
    let dir = private_data();
    set(dir.path());
    let (held, release) = (dir.path().join("held"), dir.path().join("release"));
    let hook = root.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    yinz_test_support::write_warm_script(
        &hook,
        &format!(
            ": > '{}'\nwhile [ ! -e '{}' ]; do sleep 0.05; done\n",
            held.display(),
            release.display()
        ),
    );
    let mut project = projects::validate("web-project", root.to_str().unwrap()).unwrap();
    project.worktree_dir = Some("branches".into());
    let data = yinz_storage::data_access::DataAccess::sqlite(dir.path());
    data.plugin_data()
        .define_entity(store::SHARED, "test", &store::project_def(), false)
        .unwrap();
    data.plugin_data()
        .apply(store::SHARED, &[projects::to_mutation(&project)])
        .unwrap();
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&panes.script());
    panes.shell();
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    let token = login(addr);
    let choices = call_ok(addr, "GET", "/api/agent/launch-choices", &token, "");
    let instance = choices["server_instance"].as_str().unwrap();
    let body = json!({"submission_id":format!("{instance}.held"), "kind":"codex",
        "project":"web-project", "checkout":{"type":"new","branch":"held"}})
    .to_string();
    let launch = {
        let (token, body) = (token.clone(), body.clone());
        std::thread::spawn(move || call(addr, "POST", "/api/agent/launch", Some(&token), &body))
    };
    wait_http("the checkout hook to hold the launch", || held.exists());
    session.detach_main_client();
    // Admitted with no terminal attached, while the earlier request is still open.
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").status,
        200
    );
    assert!(!launch.is_finished());
    std::fs::write(&release, "").unwrap();
    let launched = launch.join().unwrap();
    assert_eq!(launched.status, 200, "{launched}");
    let agent = panes.next("codex");
    assert_eq!(agent.cwd(), root.join("branches/held"));
    assert_eq!(
        launched.json()["pane_id"],
        format!("terminal_{}", agent.terminal_id().get())
    );
    assert_eq!(
        call(addr, "POST", "/api/agent/launch", Some(&token), &body).json(),
        launched.json()
    );
    panes.assert_none_unclaimed();
    session.quit();
    records.empty();
}

/// The in-process server's fake PTYs record the target of a launch without contacting its host.
/// A custom app serves the routes used to exercise remote launches.
#[test]
fn web_custom_app_dupes_a_remote_agent_on_its_host() {
    use serde_json::json;
    let dir = private_data();
    set(dir.path());
    let (_, url) = stage_site(dir.path(), "site");
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    claim_first_terminal_and_wait_for_prompt(&session);
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    let token = login(addr);
    let choices = call_ok(addr, "GET", "/api/agent/launch-choices", &token, "");
    let instance = choices["server_instance"].as_str().unwrap();
    let ssh = yinz_types::command::PaneTarget::ssh("build-box").unwrap();
    let remote_dir = Path::new("/remote-only/project");
    let pane = Action::NewTiledPane {
        direction: None,
        command: Some(yinz_types::input::command::RunCommandAction {
            command: "codex".into(),
            target: ssh.clone(),
            ..Default::default()
        }),
        pane_name: None,
        near_current_pane: false,
        no_focus: true,
        borderless: None,
        tab_id: None,
    };
    assert_eq!(session.run_actions_reporting(vec![pane]).0, 0);
    let remote = session.expect_pty_spawn();
    report_session_start_in(
        &session,
        remote.terminal_id(),
        "codex",
        "remote-source",
        Some(remote_dir),
    );
    let rows = call_ok(addr, "GET", "/api/agents", &token, "");
    let source = rows["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["ref"]["session_id"] == "remote-source")
        .unwrap();
    let request = json!({"submission_id":format!("{instance}.remote"),"agent":source["ref"]});
    call_ok(
        addr,
        "POST",
        "/api/agent/dupe",
        &token,
        &request.to_string(),
    );
    let child = session.expect_pty_spawn();
    assert_eq!(child.run_command().target, ssh);
    assert_eq!(child.run_command().cwd.as_deref(), Some(remote_dir));
    session.quit();
    records.empty();
}

/// The worktree root, the browser package and the provisioned Playwright browsers.
/// Missing tooling fails with the provisioning command and never skips.
fn browser_tooling() -> (PathBuf, PathBuf, OsString) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned();
    let package = root.join("yinz-builtins/src/unit/web/browser");
    let browsers = provisioned_browsers(
        &root,
        package
            .join("node_modules/playwright/package.json")
            .is_file(),
        std::env::var_os("PLAYWRIGHT_BROWSERS_PATH"),
    )
    .expect("browser test setup");
    (root, package, browsers)
}

fn provisioned_browsers(
    root: &Path,
    playwright_installed: bool,
    browsers: Option<OsString>,
) -> Result<OsString> {
    const RERUN: &str =
        "Then rerun your original command with PLAYWRIGHT_BROWSERS_PATH=target/web-browser.";
    if !playwright_installed {
        bail!(
            "The test-only Playwright package is missing. From {} run\n  npm ci --prefix \
             yinz-builtins/src/unit/web/browser --ignore-scripts --no-audit --no-fund\n{RERUN}",
            root.display()
        );
    }
    browsers.with_context(|| {
        format!(
            "PLAYWRIGHT_BROWSERS_PATH must name the provisioned browsers. From {} run\n  env \
             PLAYWRIGHT_BROWSERS_PATH=\"$PWD/target/web-browser\" node \
             yinz-builtins/src/unit/web/browser/node_modules/playwright/cli.js install firefox\n{RERUN}",
            root.display()
        )
    })
}

#[test]
fn browser_setup_preserves_test_selection() {
    for (installed, command) in [(false, "npm ci"), (true, "install firefox")] {
        let error = provisioned_browsers(Path::new("."), installed, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains(command));
        assert!(error.contains("rerun your original command with PLAYWRIGHT_BROWSERS_PATH="));
        assert!(!error.contains("web_builtin_browser_phone_flows"));
    }
}

/// Which run.mjs suite a browser test drives.
#[derive(Clone, Copy, PartialEq)]
enum BrowserSuite {
    /// The long default suite; it honours the inherited scenario selection.
    Default,
    /// The short plugin-section suite.
    Sections,
}

/// Selection knobs that apply only to the default suite. `-E 'test(web_builtin_browser_phone_flows)'`
/// also selects the sections test, and a default-suite filter, count or shard would match
/// none of its scenarios and fail it, so the sections suite always runs whole.
const DEFAULT_SUITE_SELECTION: [&str; 3] = [
    "YINZ_WEB_BROWSER_FILTER",
    "YINZ_WEB_BROWSER_EXPECT",
    "YINZ_WEB_BROWSER_SHARD",
];

/// Run run.mjs against `addr`, quit the session and assert that every scenario passed.
fn run_browser_checks(
    tooling: (PathBuf, PathBuf, OsString),
    addr: SocketAddr,
    suite: BrowserSuite,
    mut session: yinz_integration_tests::TestSession,
    records: Records,
) {
    use std::{
        process::{Command, Stdio},
        sync::mpsc,
    };
    let (root, package, browsers) = tooling;
    let mut command = Command::new("node");
    command
        .arg(package.join("run.mjs"))
        .arg(format!("http://{addr}"))
        .current_dir(&root)
        .env("PLAYWRIGHT_BROWSERS_PATH", root.join(browsers))
        .env_remove("YINZ_WEB_PASSWORD");
    if suite == BrowserSuite::Sections {
        command.arg("--suite=sections");
        for name in DEFAULT_SUITE_SELECTION {
            command.env_remove(name);
        }
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("could not start `node` (install Node.js 20 or newer): {e}"));
    // The password goes over stdin, never through arguments or the environment.
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"integration password\n")
        .unwrap();
    let pid = nix::unistd::Pid::from_raw(child.id().try_into().unwrap());
    // Echo each scenario result as run.mjs prints it, with its elapsed time, so a nextest
    // timeout shows how far the suite got and which scenario was running.
    let mut stdout_pipe = std::io::BufReader::new(child.stdout.take().unwrap());
    let echo = std::thread::spawn(move || {
        use std::io::BufRead;
        let mut text = String::new();
        let mut line = Vec::new();
        while matches!(stdout_pipe.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            let shown = String::from_utf8_lossy(&line);
            if shown.contains("integration password") {
                println!("[browser output line withheld: it contained the password]");
            } else {
                print!("{shown}");
            }
            text.push_str(&shown);
            line.clear();
        }
        text
    });
    let (done, finished) = mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let _ = done.send(child.wait_with_output());
    });
    // run.mjs bounds every wait itself; this deadline only reaps a wedged browser, so it sits
    // well above the default suite's runtime: 283 scenarios take about 1080 seconds of scenario
    // time at load 14, no single one over 25 seconds. Split it with YINZ_WEB_BROWSER_SHARD=k/n.
    // SIGTERM lets it close Firefox before exiting. The nextest override for this test in
    // .config/nextest.toml must stay above this deadline plus the SIGTERM grace.
    let output = finished
        .recv_timeout(deadlines::BROWSER)
        .unwrap_or_else(|_| {
            let _ = nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM);
            finished
                .recv_timeout(deadlines::BROWSER_SHUTDOWN)
                .expect("browser checks ignored SIGTERM")
        })
        .expect("browser checks output");
    waiter.join().unwrap();
    let stdout = echo.join().unwrap();
    session.quit();
    records.empty();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stdout.contains("integration password") && !stderr.contains("integration password"));
    assert!(
        output.status.success() && stdout.contains("browser scenarios passed"),
        "browser phone flows failed ({}); run.mjs output is echoed above:\n{stderr}",
        output.status
    );
}

#[test]
#[ignore = "needs the test-only Playwright package and Firefox; see docs/PLUGIN_TESTING.md"]
fn web_builtin_browser_phone_flows() {
    // A real Playwright Firefox drives the builtin frontend on the same default-builtin HTTP
    // session as web_builtin_production_http: the native listener, password login, bearer
    // sessions, logout, frozen pages and assets stay live. run.mjs intercepts only the agent-data
    // routes with labelled deterministic fixtures, replaying each bearer against the live
    // /api/session. Ignored by default, so the unfiltered integration suite and `cargo x ci check`
    // never need the tooling; when selected with `--run-ignored only`, missing tooling fails with
    // the provisioning command and never skips.
    let tooling = browser_tooling();

    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let checkout = tempfile::tempdir().unwrap();
    let docs = checkout.path().join("docs");
    std::fs::create_dir(&docs).unwrap();
    std::fs::write(
        docs.join("guide & notes.md"),
        "First line\n<b>File contents</b>\n",
    )
    .unwrap();
    seed_run(
        dir.path(),
        "retained-session",
        1,
        Some(checkout.path()),
        "See [the guide](docs/guide%20%26%20notes.md#L2) and docs/missing.md.",
    );
    let records = Records::new(dir.path().to_owned());
    let session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&panes.script());
    panes.shell();
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    wait_public(addr, "/login", r#"id="login-form""#);
    run_browser_checks(tooling, addr, BrowserSuite::Default, session, records);
}

/// Exercise the installed TermPanel against the real listener, including a second
/// session reached through agent-control IPC. No browser socket interception.
#[test]
#[ignore = "needs Playwright and Firefox; see docs/WEB.md"]
fn web_terminal_live_browser() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let (root, package, browsers) = browser_tooling();
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&panes.script());
    let local = panes.shell();
    let mut peer = TestRunner::new(TERMINAL_SIZE)
        .with_config("disable_session_metadata false")
        .with_data_dir(dir.path().to_owned())
        .skip_concurrency_slot()
        .start();
    let remote = claim_first_terminal_and_wait_for_prompt(&peer);
    report_session_start(&peer, remote.terminal_id(), "codex", "peer");
    report_session_start(&session, local.terminal_id(), "codex", "local");
    remote.output(b"peer ready\r\n");
    local.output(b"local ready\r\n");
    peer.wait_until("peer output", |s| s.contains("peer ready"));
    session.wait_until("local output", |s| s.contains("local ready"));
    let addr = records.serving(session.session_name());
    wait_public(addr, "/login", r#"id="login-form""#);
    let mut child = Command::new("node")
        .arg(package.join("terminal-live.mjs"))
        .arg(format!("http://{addr}"))
        .current_dir(&root)
        .env("PLAYWRIGHT_BROWSERS_PATH", root.join(browsers))
        .env_remove("YINZ_WEB_PASSWORD")
        // Playwright protocol logs include login credentials and socket hellos.
        .env_remove("DEBUG")
        .env_remove("DEBUG_FILE")
        .env_remove("PWDEBUG")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"integration password\n")
        .unwrap();
    let mut requests = Vec::new();
    for request in BufReader::new(child.stdout.take().unwrap()).lines() {
        let mode = request.unwrap();
        let bytes = format!("\x1b[32m{}\x1b[0m{mode} end\r\n", "burst ".repeat(200));
        match mode.as_str() {
            "local" | "poll" => local.output(bytes.as_bytes()),
            "peer" => remote.output(bytes.as_bytes()),
            _ => panic!("unexpected browser request"),
        }
        let owner = if mode == "peer" { &peer } else { &session };
        let marker = format!("{mode} end");
        owner.wait_until("burst delivered", |s| s.contains(&marker));
        requests.push(mode);
    }
    let status = child.wait().unwrap();
    peer.quit();
    session.quit();
    records.empty();
    assert!(status.success());
    assert_eq!(requests, ["local", "peer", "poll"]);
}

fn stage_site(dir: &Path, mode: &str) -> (PathBuf, String) {
    let grants = if mode == "annotations" {
        r#"permissions "RunCommands" "ReadApplicationState""#
    } else {
        r#"permissions "RunCommands""#
    };
    let root = yinz_test_support::stage_sdk_peer(dir, mode, grants);
    use yinz_runtime::builtin_generation::{asset_dir, copy_tree};
    copy_tree(&asset_dir().join("web/static"), &root.join("static")).unwrap();
    if mode == "sections" {
        copy_section_modules(&root);
    }
    (
        root.join("plugin.kdl"),
        format!("file:{}", root.join("plugin.kdl").display()),
    )
}

fn copy_section_modules(root: &Path) {
    yinz_runtime::builtin_generation::copy_tree(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/web-sections"),
        &root.join("sections"),
    )
    .unwrap();
}

fn section_fixture_session(dir: &Path) -> (yinz_integration_tests::TestSession, Records) {
    let (_, url) = stage_site(dir, "sections");
    let records = Records::new(dir.to_owned());
    let session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.to_owned())
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    (session, records)
}

/// The fixture publishes '/' and '/login' once per registration, so earlier
/// snapshots are served in between. Wait for the last registration on both pages.
fn wait_sections_published(addr: SocketAddr) {
    for path in ["/", "/login"] {
        wait_public(addr, path, r#""id":"filler-8""#);
    }
}

#[test]
fn web_sections_fixture_publishes_bootstrap_nested_assets_and_authenticated_routes() {
    yinz_integration_tests::test_env::init();
    let dir = private_data();
    set(dir.path());
    let (mut session, records) = section_fixture_session(dir.path());
    claim_first_terminal_and_wait_for_prompt(&session);
    let addr = records.serving(session.session_name());
    wait_sections_published(addr);
    let page = get(addr, "/");
    for part in [
        r#""sections":["#,
        r#""id":"fixture""#,
        r#""label":"Fixture""#,
        r#""module":"/static/plugins/fixture/main.js""#,
        r#""id":"fixture-broken""#,
    ] {
        assert!(page.contains(part), "{part} missing from:\n{page}");
    }
    // The native policy is unchanged for a page that registers sections.
    let csp = "content-security-policy: default-src 'none'; script-src 'self'; worker-src 'self'; \
               style-src 'self'; img-src 'self' data:; font-src 'self'; connect-src 'self'; \
               manifest-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n";
    assert!(
        page.to_ascii_lowercase()
            .contains(&csp.to_ascii_lowercase()),
        "{page}"
    );
    // Nested asset prefixes resolve by longest match beside the app's /static/.
    let module = get(addr, "/static/plugins/fixture/main.js");
    assert!(module.starts_with("HTTP/1.1 200"), "{module}");
    assert!(
        module.contains("export function mount(element, ctx)"),
        "{module}"
    );
    let app = get(addr, "/static/app.js");
    assert!(
        app.starts_with("HTTP/1.1 200") && app.contains("SectionPage"),
        "{app}"
    );
    assert!(get(addr, "/static/plugins/fixture/missing.js").starts_with("HTTP/1.1 404"));
    // Section data stays behind the native bearer check.
    let anonymous = api(addr, "GET", "/api/plugins/fixture/status", None, "");
    assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
    let token = login(addr);
    let signed = api(addr, "GET", "/api/plugins/fixture/status", Some(&token), "");
    assert!(signed.starts_with("HTTP/1.1 200"), "{signed}");
    assert!(signed.ends_with(r#"{"label":"Phone"}"#), "{signed}");
    session.quit();
    records.empty();
}

/// Stage a plugin that only adds sections to the builtin app, in its own directory. Returns its
/// directory and target.
fn stage_section_plugin(dir: &Path, name: &str) -> (PathBuf, String) {
    let root = dir.join(name);
    std::fs::create_dir(&root).unwrap();
    let root = yinz_test_support::stage_sdk_peer(
        &root,
        "web-section",
        r#"permissions "RunCommands" "ReadApplicationState""#,
    );
    copy_section_modules(&root);
    let url = format!("file:{}", root.join("plugin.kdl").display());
    (root, url)
}

/// The builtin app with these shared section plugins in `load_plugins`.
fn registered_section_session(
    dir: &Path,
    panes: &Panes,
    plugins: &[(&str, &str)],
) -> (yinz_integration_tests::TestSession, Records) {
    section_session(dir, panes, plugins, None)
}

fn action_session(
    dir: &Path,
    panes: &Panes,
    plugins: &[(&str, &str)],
) -> (yinz_integration_tests::TestSession, Records) {
    let layout = r##"layout {
        pane metadata=r#"{"swamp.issue":{"id":3618,"status":"triaged","run":"codex:web-native","events":[{"revision":1,"note":"Reviewed <ok>"},{"revision":2,"note":"off-page"}],"title":"Fix login","assignees":"Jo, Sam","audit":"selected-private"},"other.secret":"unselected-private"}"#
    }"##;
    section_session(dir, panes, plugins, Some(layout))
}

fn section_session(
    dir: &Path,
    panes: &Panes,
    plugins: &[(&str, &str)],
    layout: Option<&str>,
) -> (yinz_integration_tests::TestSession, Records) {
    let mut runner = TestRunner::new(TERMINAL_SIZE);
    if let Some(layout) = layout {
        runner = runner.with_layout(yinz_types::data::LayoutInfo::Stringified(layout.into()));
    }
    let plugins: String = plugins
        .iter()
        .map(|(url, sections)| format!("{url:?} {{ shared true; sections {sections:?}; }}\n"))
        .collect();
    let records = Records::new(dir.to_owned());
    let session = runner
        .with_data_dir(dir.to_owned())
        .with_config(&format!(
            "web {{ enabled true; port 0; }}\nload_plugins {{\n{plugins}}}"
        ))
        .start_with_plugin_server(&panes.script());
    (session, records)
}

/// The sections in the bootstrap configuration of a published page.
fn page_sections(addr: SocketAddr, path: &str) -> Option<serde_json::Value> {
    let page = get(addr, path);
    let (_, config) = page.split_once(r#"id="yinz-config">"#)?;
    let config: serde_json::Value =
        serde_json::from_str(config.split_once("</script>")?.0).unwrap();
    Some(config["sections"].clone())
}

/// Wait until both pages list exactly these section IDs. Plugins load in any order.
#[track_caller]
fn wait_sections(addr: SocketAddr, expected: &[&str]) {
    let listed = |path| {
        let sections = page_sections(addr, path)?;
        let mut ids: Vec<_> = sections
            .as_array()
            .into_iter()
            .flatten()
            .map(|section| section["id"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        Some(ids)
    };
    wait_http("the pages' plugin sections", || {
        ["/", "/login"]
            .into_iter()
            .all(|path| listed(path).is_some_and(|ids| ids == expected))
    });
}

fn section_status(addr: SocketAddr, token: &str, id: &str) -> Reply {
    call(
        addr,
        "GET",
        &format!("/api/plugins/{id}/status"),
        Some(token),
        "",
    )
}

#[track_caller]
fn assert_section_answers(addr: SocketAddr, token: &str, id: &str) {
    let reply = section_status(addr, token, id);
    assert_eq!(reply.status, 200, "{reply}");
    assert_eq!(
        reply.json(),
        serde_json::json!({"section": id, "label": "Phone"})
    );
}

#[test]
fn web_registered_sections_map_live_agent_cards_and_drop_them_on_unload() {
    use yinz_types::cli::PluginOperation;
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let (_, url) = stage_section_plugin(dir.path(), "issues");
    let (_, rival) = stage_section_plugin(dir.path(), "rival");
    let (mut session, records) = action_session(dir.path(), &panes, &[(&url, "lab")]);
    let terminal = panes.shell();
    let addr = records.serving(session.session_name());
    wait_sections(addr, &["lab"]);
    let token = login(addr);
    assert_section_answers(addr, &token, "lab");
    let run = seed_retained_run(
        dir.path(),
        session.session_name(),
        terminal.terminal_id().get(),
    );
    report_codex_session_start(&session, terminal.terminal_id());
    let list = || {
        let reply = call(addr, "GET", "/api/agents", Some(&token), "");
        assert_eq!(reply.status, 200, "{reply}");
        for secret in [
            "pane_annotations",
            "swamp.issue",
            "other.secret",
            "selected-private",
        ] {
            assert!(!reply.text().contains(secret), "leaked {secret}");
        }
        reply.json()
    };
    wait_http("annotated live agent", || {
        list()["agents"][0]["plugin_cards"][0]["inspector"].is_object()
    });
    let row = &list()["agents"][0];
    assert_eq!(row["ref"]["session_id"], "web-native");
    let original = &page_sections(addr, "/").unwrap()[0];
    let registration = original["registration"].as_str().unwrap();
    assert!(!registration.is_empty());
    let mut cards = row["plugin_cards"].clone();
    let tab = cards[0]
        .as_object_mut()
        .unwrap()
        .remove("inspector")
        .unwrap();
    assert_eq!(tab["label"], "Lab");
    assert_eq!(list()["plugin_sections"][0], *original);
    let module = format!("/static/plugins/_/{registration}/lab/main.js");
    let file = call(addr, "GET", &module, None, "");
    assert_eq!(file.status, 200);
    assert!(file.text().contains("mountInspector"));
    let discussion = |expected: &str| {
        api_headers(
            addr,
            "GET",
            "/api/plugins/lab/issues/3618",
            Some(&token),
            "",
            &format!("X-Yinz-Section-Registration: {expected}\r\n"),
        )
    };
    assert!(discussion(registration).starts_with("HTTP/1.1 200"));
    let card_action = cards[0].as_object_mut().unwrap().remove("action").unwrap();
    assert_eq!(card_action["selection"]["agent"], row["ref"]);
    assert_eq!(
        cards,
        serde_json::json!([{
            "id":"issue","section":"lab","registration":registration,
            "badge":true,"text":"#3618 · triaged","path":"issues/3618"
        },{
            "id":"title","section":"lab","registration":registration,
            "badge":false,"text":"Fix login"
        },{
            "id":"assignees","section":"lab","registration":registration,
            "badge":false,"text":"Assignees: Jo, Sam"
        }])
    );
    assert_ne!(row["state"], "triaged");
    assert!(!row["html"].as_str().unwrap().contains("triaged"));
    let history = |fields: &[(&str, &str)]| {
        let reply = call(
            addr,
            "GET",
            &query("/api/history", fields),
            Some(&token),
            "",
        );
        assert_eq!(reply.status, 200, "{reply}");
        for secret in [
            "pane_annotations",
            "swamp.issue",
            "selected-private",
            "off-page",
        ] {
            assert!(!reply.text().contains(secret), "leaked {secret}");
        }
        reply.json()
    };
    let id = row["id"].as_str().unwrap();
    let stored = history(&[("run", &run.id)]);
    assert!(stored.get("plugin_timeline").is_none());
    let current = history(&[("run", "old-run"), ("agent", id)]);
    assert_eq!(current["retargeted"], true);
    assert_eq!(current["events"], stored["events"]);
    let display = &current["plugin_timeline"];
    assert_eq!(display["run"], run.id);
    assert_eq!(display["links"][0], cards[0]);
    assert_eq!(display["inspectors"], serde_json::json!([tab["version"]]));
    assert_eq!(display["notes"][0]["registration"], registration);
    let mut notes = display["notes"][0]["events"].clone();
    let event_action = notes[0].as_object_mut().unwrap().remove("action").unwrap();
    assert_eq!(event_action["selection"]["event"]["revision"], 1);
    assert_eq!(
        notes,
        serde_json::json!([{"revision":1,"text":"Reviewed <ok>","version":display["notes"][0]["versions"][0]}])
    );
    assert!(!current["events"].to_string().contains("Reviewed"));
    configured_operation(&session, PluginOperation::Stop, &url);
    wait_sections(addr, &[]);
    let after = &list()["agents"][0];
    assert_eq!(after["ref"], row["ref"]);
    assert!(after.get("plugin_cards").is_none());
    assert_eq!(list()["plugin_sections"], serde_json::json!([]));

    let unloaded = history(&[("run", &run.id), ("agent", id)]);
    assert!(unloaded.get("plugin_timeline").is_none());
    assert_eq!(unloaded["events"], stored["events"]);

    start_section_plugin(&session, &rival, "lab");
    wait_sections(addr, &["lab"]);
    let replacement = &page_sections(addr, "/").unwrap()[0];
    assert_eq!(replacement["module"], original["module"]);
    let next = replacement["registration"].as_str().unwrap();
    assert_ne!(registration, next);
    wait_http("the new owner's agent card", || {
        list()["agents"][0]["plugin_cards"][0]["registration"] == next
    });
    assert_eq!(call(addr, "GET", &module, None, "").status, 404);
    // A browser can reuse the evaluated module without another asset fetch.
    assert!(discussion(registration).starts_with("HTTP/1.1 503"));
    assert!(discussion(next).starts_with("HTTP/1.1 200"));
    assert_section_answers(addr, &token, "lab");
    let replacement_tab = &list()["agents"][0]["plugin_cards"][0]["inspector"];
    assert_ne!(tab["publisher"], replacement_tab["publisher"]);
    let replaced = history(&[("run", &run.id), ("agent", id)]);
    assert_eq!(
        replaced["plugin_timeline"]["inspectors"][0],
        replacement_tab["version"]
    );
    assert_eq!(
        replaced["plugin_timeline"]["links"][0]["registration"],
        next
    );
    let post = |action: &serde_json::Value| {
        call(
            addr,
            "POST",
            "/api/plugins/lab/yinz-agent-action",
            Some(&token),
            &action["selection"].to_string(),
        )
    };
    assert_eq!(post(&card_action).status, 409);
    assert_eq!(post(&event_action).status, 409);
    let replacement_card = &list()["agents"][0]["plugin_cards"][0]["action"];
    let replacement_event = &replaced["plugin_timeline"]["notes"][0]["events"][0]["action"];
    assert_eq!(post(replacement_card).status, 200);
    report_session_start(&session, terminal.terminal_id(), "codex", "replacement");
    wait_http("the same pane has a new conversation", || {
        list()["agents"][0]["ref"]["session_id"] == "replacement"
    });
    let reused = history(&[("run", &run.id), ("agent", id)]);
    // The report takes effect before the recorder necessarily rebinds the run.
    // Neither the inherited run nor the eventual replacement can use this mapping.
    assert_eq!(post(replacement_card).status, 409);
    assert_eq!(post(replacement_event).status, 409);
    assert_eq!(reused["live"]["ref"]["session_id"], "replacement");
    assert!(reused.get("plugin_timeline").is_none());
    assert_eq!(history(&[("run", &run.id)])["events"], stored["events"]);
    session.quit();
    records.empty();
}

#[test]
fn web_registered_sections_join_the_builtin_app_with_assets_and_authenticated_routes() {
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let (_, url) = stage_section_plugin(dir.path(), "first");
    let (_, rival) = stage_section_plugin(dir.path(), "second");
    let (mut session, records) = registered_section_session(
        dir.path(),
        &panes,
        &[(&url, "fixture,fixture-broken"), (&rival, "rival")],
    );
    let addr = records.serving(session.session_name());
    wait_sections(addr, &["fixture", "fixture-broken", "rival"]);
    let sections = page_sections(addr, "/").unwrap();
    assert_eq!(sections, page_sections(addr, "/login").unwrap());
    let fixture = sections
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "fixture")
        .unwrap();
    assert_eq!(fixture["label"], "Fixture");
    assert_eq!(fixture["module"], "/static/plugins/fixture/main.js");
    assert!(fixture["registration"].is_string());

    // The same policy as an app without sections, for the pages and the public modules.
    let page = fetch(addr, "GET", "/", "");
    assert_page(&page);
    let module = fetch(addr, "GET", "/static/plugins/fixture/main.js", "");
    assert_eq!(module.status, 200, "{module}");
    assert!(module
        .text()
        .contains("export function mount(element, ctx)"));
    assert_eq!(
        page.header("content-security-policy"),
        Some(
            "default-src 'none'; script-src 'self'; worker-src 'self'; style-src 'self'; \
             img-src 'self' data:; font-src 'self'; connect-src 'self'; manifest-src 'self'; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
        )
    );
    for (path, status) in [
        ("/static/app.js", 200),
        ("/static/plugins/fixture-broken/broken.js", 200),
        ("/static/plugins/fixture/missing.js", 404),
        ("/static/plugins/unknown/main.js", 404),
    ] {
        assert_eq!(fetch(addr, "GET", path, "").status, status, "{path}");
    }

    // Signed out, a section that exists and one that does not look the same.
    let anonymous = |path| call(addr, "GET", path, None, "");
    let known = anonymous("/api/plugins/fixture/status");
    let unknown = anonymous("/api/plugins/unknown/status");
    assert_eq!((known.status, unknown.status), (401, 401));
    assert_eq!(known.body, unknown.body);

    let token = login(addr);
    for id in ["fixture", "fixture-broken", "rival"] {
        assert_section_answers(addr, &token, id);
    }
    let signed = |path| call(addr, "GET", path, Some(&token), "");
    assert_eq!(
        signed("/api/plugins/fixture").error_code(404),
        "section_route"
    );
    for app in ["/api/plugins/unknown/status", "/api/plugins"] {
        assert_eq!(signed(app).error_code(404), "not_found", "{app}");
    }
    assert_eq!(signed("/api/agents").status, 200);

    // The rest of the web surface stays reserved for the app.
    let refusals = signed("/api/plugins/fixture/refusals").json();
    for command in ["HttpAssets", "HttpPublish", "AgentView", "GetHttpSections"] {
        let error = refusals[command].as_str().unwrap();
        assert!(error.contains("reserved for"), "{command}: {error}");
    }
    assert_page(&fetch(addr, "GET", "/", ""));
    session.quit();
    records.empty();
}

#[test]
fn web_registered_sections_keep_their_owner_through_reload_and_leave_on_unload() {
    use yinz_types::cli::PluginOperation as Op;
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let (owner_dir, owner) = stage_section_plugin(dir.path(), "owner");
    let (_, rival) = stage_section_plugin(dir.path(), "rival");
    let (mut session, records) = registered_section_session(dir.path(), &panes, &[(&owner, "lab")]);
    let addr = records.serving(session.session_name());
    wait_sections(addr, &["lab"]);
    let token = login(addr);
    assert_section_answers(addr, &token, "lab");

    // Started once the app is ready. Its second section works although the first is taken.
    start_section_plugin(&session, &rival, "lab,rival");
    wait_sections(addr, &["lab", "rival"]);
    let results = call_ok(addr, "GET", "/api/plugins/rival/registrations", &token, "");
    let refused = results[0]["error"].as_str().unwrap();
    assert!(refused.contains("belongs to another plugin"), "{results}");
    assert_eq!(
        results[1],
        serde_json::json!({"id": "rival", "error": null})
    );

    // A reload ends the requests that the plugin holds and keeps its section.
    std::thread::scope(|scope| {
        let held = scope.spawn(|| call(addr, "GET", "/api/plugins/lab/held", Some(&token), ""));
        wait_http("the held request's delivery", || {
            owner_dir.join("held").exists()
        });
        configured_operation(&session, Op::Reload, &owner);
        let held = held.join().unwrap();
        assert_eq!(held.status, 503, "{held}");
        assert_eq!(held.header("retry-after"), Some("5"));
    });
    wait_http("the reloaded section", || {
        section_status(addr, &token, "lab").status == 200
    });
    wait_sections(addr, &["lab", "rival"]);
    let late = std::fs::read_to_string(owner_dir.join("before-close")).unwrap();
    assert!(late.contains("only a running plugin"), "{late}");

    configured_operation(&session, Op::Stop, &owner);
    wait_sections(addr, &["rival"]);
    assert_eq!(
        section_status(addr, &token, "lab").error_code(404),
        "not_found"
    );
    assert_eq!(
        fetch(addr, "GET", "/static/plugins/lab/main.js", "").status,
        404
    );
    // The freed ID is available to the plugin that asked for it.
    configured_operation(&session, Op::Reload, &rival);
    wait_sections(addr, &["lab", "rival"]);
    assert_section_answers(addr, &token, "lab");
    configured_operation(&session, Op::Stop, &rival);
    wait_sections(addr, &[]);
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").status,
        200
    );
    session.quit();
    records.empty();
}

/// Start a shared section plugin in a running session.
fn start_section_plugin(session: &yinz_integration_tests::TestSession, url: &str, ids: &str) {
    let configuration = [("shared", "true"), ("sections", ids)]
        .map(|(key, value)| (key.to_owned(), value.to_owned()));
    let mut run =
        yinz_runtime::plugin_location::run_plugin_or_alias_from_url(url, &None, None, None)
            .unwrap()
            .get_run_plugin()
            .unwrap();
    for (key, value) in &configuration {
        run.configuration.insert(key.clone(), value.clone());
    }
    yinz_client::store_client::plugin_request(
        &session.session_target(),
        yinz_types::cli::PluginRequest {
            operation: yinz_types::cli::PluginOperation::Start,
            target: Some(url.into()),
            configuration: Some(configuration.into()),
            fallback: Some(run),
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap();
}

#[test]
fn web_registered_sections_survive_an_app_reload_and_their_own_plugins_crash() {
    use yinz_types::cli::PluginOperation as Op;
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let (_, lab) = stage_section_plugin(dir.path(), "lab");
    let (_, other) = stage_section_plugin(dir.path(), "other");
    let (mut session, records) =
        registered_section_session(dir.path(), &panes, &[(&lab, "lab"), (&other, "other")]);
    let addr = records.serving(session.session_name());
    wait_sections(addr, &["lab", "other"]);
    let token = login(addr);
    let generation = || {
        records
            .values
            .wait_until("the app is ready", default_timeout(), |rows| {
                rows.iter().find_map(|row| {
                    let status = row.application.as_ref()?;
                    status.ready().then_some(status.generation)
                })
            })
    };
    let before = generation();
    let reloaded = |before| {
        records
            .values
            .wait_until("the reloaded app", default_timeout(), |rows| {
                rows.iter().find_map(|row| {
                    let status = row.application.as_ref()?;
                    (status.ready() && status.generation != before).then_some(())
                })
            })
    };
    configured_operation(&session, Op::Reload, "yinz:web");
    reloaded(before);
    wait_sections(addr, &["lab", "other"]);
    for id in ["lab", "other"] {
        assert_section_answers(addr, &token, id);
    }

    let crash = call(addr, "GET", "/api/plugins/lab/crash", Some(&token), "");
    assert!([502, 503].contains(&crash.status), "{crash}");
    wait_http("the crashed plugin's module to go away", || {
        fetch(addr, "GET", "/static/plugins/lab/main.js", "").status == 404
    });
    // An app that reads the sections now still lists it, so a browser reload keeps its link.
    let before = generation();
    configured_operation(&session, Op::Reload, "yinz:web");
    reloaded(before);
    wait_sections(addr, &["lab", "other"]);
    // Its ID stays reserved, so no other plugin or the app answers for it.
    let reserved = section_status(addr, &token, "lab");
    assert_eq!(reserved.status, 503, "{reserved}");
    assert_eq!(reserved.header("retry-after"), Some("5"));
    assert_section_answers(addr, &token, "other");
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").status,
        200
    );
    // Reloading the crashed plugin restores the section at the same address.
    configured_operation(&session, Op::Reload, &lab);
    wait_http("the recovered section", || {
        section_status(addr, &token, "lab").status == 200
    });
    wait_sections(addr, &["lab", "other"]);
    assert_eq!(
        fetch(addr, "GET", "/static/plugins/lab/main.js", "").status,
        200
    );
    session.quit();
    records.empty();
}

#[test]
#[ignore = "needs the test-only Playwright package and Firefox; see docs/PLUGIN_TESTING.md"]
fn web_builtin_browser_phone_flows_plugin_sections() {
    // The same live listener and native login as web_builtin_browser_phone_flows, with an
    // external plugin that registers its sections with the builtin app. run.mjs
    // --suite=sections leaves /api/plugins/* live and intercepts the usual agent-data routes.
    // It ignores the default suite's YINZ_WEB_BROWSER_FILTER, _EXPECT and _SHARD
    // (DEFAULT_SUITE_SELECTION).
    let tooling = browser_tooling();
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let (_, url) = stage_section_plugin(dir.path(), "browser");
    let fillers = "lab,filler-4,filler-5,filler-6,filler-7,filler-8";
    let ids = format!("fixture,fixture-broken,{fillers}");
    let (session, records) = action_session(dir.path(), &panes, &[(&url, &ids)]);
    let terminal = panes.shell();
    let run = seed_retained_run(
        dir.path(),
        session.session_name(),
        terminal.terminal_id().get(),
    );
    append_reply(dir.path(), &run);
    report_codex_session_start(&session, terminal.terminal_id());
    let addr = records.serving(session.session_name());
    let mut expected: Vec<_> = ids.split(',').collect();
    expected.sort();
    wait_sections(addr, &expected);
    run_browser_checks(tooling, addr, BrowserSuite::Sections, session, records);
}

fn break_site(entry: &Path, mode: &str) -> String {
    let healthy = std::fs::read_to_string(entry).unwrap();
    std::fs::write(entry, healthy.replace(r#""site""#, &format!("{mode:?}"))).unwrap();
    healthy
}

fn startup_recovery(method: &str, path: &str, unpublished: bool) {
    use yinz_types::web::{ApplicationFailure, ApplicationPhase as Phase, ApplicationStatus};
    yinz_integration_tests::test_env::init();
    let dir = private_data();
    set(dir.path());
    let (entry, url) = stage_site(dir.path(), "site");
    let healthy = break_site(
        &entry,
        if unpublished {
            "unpublished"
        } else {
            "unpublishable"
        },
    );
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    let addr = records.serving(session.session_name());
    let application = |what: &str, reached: &dyn Fn(&ApplicationStatus) -> bool| {
        records
            .values
            .wait_until(what, Duration::from_secs(90), |rows| {
                rows.iter()
                    .any(|r| r.application.as_ref().is_some_and(reached))
                    .then_some(())
            });
    };
    if unpublished {
        // The host has read the broken source once its generation is known. Repair it now: a
        // retry starts 1 s after the publication deadline, and one that still read the broken
        // source would spend another 60 s deadline before the next.
        application("configured application loading", &|s| {
            s.phase == Phase::Loading && s.generation.is_some()
        });
    } else {
        application("first configured application failure", &|s| {
            s.phase == Phase::Retrying
        });
    }
    let first = fetch(addr, method, path, "");
    assert_eq!(first.status, 503, "{first}");
    assert!(first.header("retry-after").is_some());
    if method == "HEAD" {
        assert!(first.body.is_empty());
    } else {
        assert!(first.text().contains("http-equiv=\"refresh\""));
        assert!(!first.text().contains("secret"));
    }
    std::fs::write(&entry, healthy).unwrap();
    if unpublished {
        application("publication deadline", &|s| {
            s.failure == Some(ApplicationFailure::PublicationDeadline) || s.attempts > 1
        });
    }
    // Recovery traffic is deliberately only this public navigation method/path. No login,
    // authenticated API, plugin reload, or direct activation supplies the retry signal.
    let done = Watched::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = std::time::Instant::now() + default_timeout();
            while std::time::Instant::now() < deadline {
                let reply = fetch(addr, method, path, "");
                if reply.status == 200 {
                    *done.lock() = true;
                    return;
                }
                assert_eq!(reply.status, 503, "{reply}");
                std::thread::park_timeout(Duration::from_millis(20));
            }
        });
        done.wait_until(
            "public-only configured app recovery",
            default_timeout(),
            |done| done.then_some(()),
        );
    });
    assert_builtin_site(addr);
    let status = records.values.wait_until(
        "recovered application readiness",
        default_timeout(),
        |rows| {
            rows.iter()
                .find_map(|r| r.application.as_ref().filter(|s| s.ready()).cloned())
        },
    );
    assert!((2..=4).contains(&status.attempts), "{status:?}");
    assert!(status.failure.is_none());
    assert_eq!(call(addr, "GET", "/api/agents", None, "").status, 401);
    let token = login(addr);
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").status,
        200
    );
    session.quit();
    records.empty();
}
#[test]
fn web_startup_get_root_recovers() {
    startup_recovery("GET", "/", false);
}
#[test]
fn web_startup_get_login_recovers() {
    startup_recovery("GET", "/login", false);
}
#[test]
fn web_startup_head_only_recovers() {
    startup_recovery("HEAD", "/", false);
}
#[test]
fn web_startup_unpublished_deadline_recovers() {
    startup_recovery("GET", "/login", true);
}

#[test]
fn web_startup_builtin_recovers_with_its_static_tree() {
    use yinz_types::web::ApplicationPhase as Phase;
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let assets = dir.path().join("plugins/builtins/web/static");
    let missing = dir.path().join("static-elsewhere");
    std::fs::rename(&assets, &missing).unwrap();
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&panes.script());
    let addr = records.serving(session.session_name());
    let failure = records.values.wait_until(
        "builtin app failed without its assets",
        default_timeout(),
        |rows| {
            rows.iter().find_map(|row| {
                row.application
                    .as_ref()
                    .filter(|status| status.phase == Phase::Retrying)
                    .cloned()
            })
        },
    );
    assert!(failure.failure.is_some(), "{failure:?}");
    let reply = fetch(addr, "GET", "/", "");
    assert_eq!(reply.status, 503, "{reply}");
    assert!(!reply.text().contains("static"), "{reply}");
    std::fs::rename(&missing, &assets).unwrap();
    wait_public(addr, "/login", r#"id="login-form""#);
    assert_builtin_site(addr);
    let status =
        records
            .values
            .wait_until("recovered builtin application", default_timeout(), |rows| {
                rows.iter()
                    .find_map(|row| row.application.as_ref().filter(|s| s.ready()).cloned())
            });
    assert!((2..=4).contains(&status.attempts), "{status:?}");
    call_ok(addr, "GET", "/api/agents", &login(addr), "");
    session.quit();
    records.empty();
}

/// The builtin app with `scheme` planted where earlier releases installed its entrypoint.
fn assert_builtin_app_without(scheme: Option<&str>) {
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let entry = dir.path().join("plugins/builtins/web.scm");
    assert!(!entry.exists(), "the installation ships no web entrypoint");
    let large = entry.with_file_name("too-large.scm");
    let bytes = vec![b'x'; 9 * 1024 * 1024];
    if let Some(scheme) = scheme {
        std::fs::write(&large, &bytes).unwrap();
        std::fs::write(&entry, scheme).unwrap();
    }
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&panes.script());
    let addr = records.serving(session.session_name());
    wait_public(addr, "/login", r#"id="login-form""#);
    assert_builtin_site(addr);
    let status = records
        .values
        .wait_until("builtin app ready", default_timeout(), |rows| {
            rows.iter()
                .find_map(|row| row.application.as_ref().filter(|s| s.ready()).cloned())
        });
    assert_eq!(status.attempts, 1, "{status:?}");
    let agents = call_ok(addr, "GET", "/api/agents", &login(addr), "");
    assert_eq!(agents["session"], session.session_name());
    session.quit();
    records.empty();
    if let Some(scheme) = scheme {
        assert_eq!(std::fs::read_to_string(entry).unwrap(), scheme);
        assert!(std::fs::read(large).unwrap() == bytes);
    }
}

#[test]
fn web_builtin_clean_install_without_scheme() {
    assert_builtin_app_without(None);
}

#[test]
fn web_builtin_ignores_stale_scheme() {
    for scheme in [
        r#"(define (load configuration)
  (for-each (lambda (path)
      (yinz-command (hash "HttpPublish" (hash "path" path
        "content_type" "text/html; charset=utf-8" "body" "stale scheme app"))))
    '("/" "/login")))"#,
        r#"(define (load configuration) (error "stale scheme app"))"#,
    ] {
        assert_builtin_app_without(Some(scheme));
    }
}

#[test]
fn web_startup_exhaustion_stays_terminal_under_public_polling() {
    use yinz_types::web::ApplicationPhase as Phase;
    let dir = private_data();
    set(dir.path());
    let (entry, url) = stage_site(dir.path(), "site");
    break_site(&entry, "unpublishable");
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    let addr = records.serving(session.session_name());
    let failed = std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = std::time::Instant::now() + Duration::from_secs(50);
            while std::time::Instant::now() < deadline {
                assert_eq!(fetch(addr, "HEAD", "/login", "").status, 503);
                if records.values.lock().iter().any(|r| {
                    r.application
                        .as_ref()
                        .is_some_and(|s| s.phase == Phase::Failed)
                }) {
                    return;
                }
                std::thread::park_timeout(Duration::from_millis(20));
            }
        });
        records.values.wait_until(
            "finite automatic retry budget exhausted",
            Duration::from_secs(50),
            |rows| {
                rows.iter().find_map(|r| {
                    r.application
                        .as_ref()
                        .filter(|s| s.phase == Phase::Failed)
                        .cloned()
                })
            },
        )
    });
    assert_eq!(failed.attempts, 4);
    assert!(failed.retry_after_s.is_none());
    for _ in 0..20 {
        let reply = fetch(addr, "GET", "/", "");
        assert_eq!(reply.status, 503);
        assert!(reply.text().contains("Yinz web is unavailable"));
        assert!(!reply.text().contains("http-equiv=\"refresh\""));
        assert!(!reply.text().contains("private"));
    }
    assert_eq!(fetch(addr, "GET", "/healthz", "").status, 200);
    session.quit();
    records.empty();
}

#[test]
fn web_startup_recovery_preserves_existing_bearer_and_push_subscription() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use yinz_types::{
        cli::{PluginOperation, PluginRequest},
        web::ApplicationPhase as Phase,
    };
    let dir = private_data();
    set(dir.path());
    let (entry, url) = stage_site(dir.path(), "site");
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    let ready = records
        .values
        .wait_until("initial ready application", default_timeout(), |rows| {
            rows.iter()
                .find_map(|r| r.application.as_ref().filter(|s| s.ready()).cloned())
        });
    let token = login(addr);
    let mut key = [0; 65];
    key[0] = 4;
    let push = serde_json::json!({"endpoint":"https://fcm.googleapis.com/yinz-141", "keys":{"p256dh":URL_SAFE_NO_PAD.encode(key), "auth":URL_SAFE_NO_PAD.encode([0;16])}}).to_string();
    assert_eq!(
        call(addr, "POST", "/api/push", Some(&token), &push).status,
        200
    );
    let before = std::fs::read(dir.path().join("web/push.json")).unwrap();
    let healthy = break_site(&entry, "unpublishable");
    // Explicit reload induces the failure, after creating the sign-in. It does not repair it.
    yinz_client::store_client::plugin_request(
        &session.session_target(),
        PluginRequest {
            operation: PluginOperation::Reload,
            target: Some(format!("plugin_{}", ready.target.unwrap())),
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap();
    records.values.wait_until(
        "publication failure after reload",
        default_timeout(),
        |rows| {
            rows.iter()
                .any(|r| {
                    r.application
                        .as_ref()
                        .is_some_and(|s| s.phase == Phase::Retrying)
                })
                .then_some(())
        },
    );
    std::fs::write(&entry, healthy).unwrap();
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    assert_builtin_site(addr);
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").status,
        200
    );
    assert_eq!(
        std::fs::read(dir.path().join("web/push.json")).unwrap(),
        before
    );
    session.quit();
    records.empty();
}

fn configured_operation(
    session: &yinz_integration_tests::TestSession,
    operation: yinz_types::cli::PluginOperation,
    target: &str,
) {
    yinz_client::store_client::plugin_request(
        &session.session_target(),
        yinz_types::cli::PluginRequest {
            operation,
            target: Some(target.into()),
            configuration: None,
            fallback: yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
                target, &None, None, None,
            )
            .unwrap()
            .get_run_plugin(),
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap();
}

#[test]
fn web_startup_peer_two_clients_reload_keeps_site_and_bearer() {
    use yinz_types::cli::PluginOperation;
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; plugin \"yinz:web\"; }")
        .start_with_plugin_server(&panes.script());
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    assert_builtin_site(addr);
    let token = login(addr);
    let peer = session.attach_client(TERMINAL_SIZE);
    peer.wait_until("second terminal client attached", |g| g.tab_bar_appears());
    let initial = records.values.wait_until(
        "ready before two-client reload",
        default_timeout(),
        |rows| {
            rows.iter()
                .find_map(|r| r.application.as_ref().filter(|s| s.ready()).cloned())
        },
    );
    configured_operation(&session, PluginOperation::Reload, "yinz:web");
    let ready = records.values.wait_until(
        "two-client reload and rejected peer complete",
        default_timeout(),
        |rows| {
            rows.iter().find_map(|r| {
                r.application
                    .as_ref()
                    .filter(|s| {
                        s.ready()
                            && s.generation != initial.generation
                            && s.publication_rejection.is_some()
                    })
                    .cloned()
            })
        },
    );
    assert_eq!(ready.target, initial.target);
    assert_eq!(ready.attempts, 1);
    assert_builtin_site(addr);
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").status,
        200
    );
    peer.quit();
    session.quit();
    records.empty();
}

#[test]
fn web_startup_stopped_app_requires_explicit_start_and_preserves_bearer() {
    use yinz_types::{cli::PluginOperation, web::ApplicationPhase as Phase};
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; plugin \"yinz:web\"; }")
        .start_with_plugin_server(&panes.script());
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    let token = login(addr);
    configured_operation(&session, PluginOperation::Stop, "yinz:web");
    let stopped = records
        .values
        .wait_until("configured app stopped", default_timeout(), |rows| {
            rows.iter().find_map(|r| {
                r.application
                    .as_ref()
                    .filter(|s| s.phase == Phase::Stopped)
                    .cloned()
            })
        });
    for path in ["/", "/login"] {
        let reply = fetch(addr, "GET", path, "");
        assert_eq!(reply.status, 503);
        assert!(!reply.text().contains("http-equiv=\"refresh\""));
        assert!(reply.text().contains("Yinz web is unavailable"));
    }
    // Request completion is a plugin-thread round trip after stop and its cleanup.
    configured_operation(&session, PluginOperation::List, "yinz:web");
    assert!(stopped.retry_after_s.is_none());
    configured_operation(&session, PluginOperation::Start, "yinz:web");
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    assert_builtin_site(addr);
    assert_eq!(
        call(addr, "GET", "/api/agents", Some(&token), "").status,
        200
    );
    session.quit();
    records.empty();
}

/// A disposable nonshared app. The second client identifies itself by its own timezone,
/// avoiding assumptions about numeric client IDs allocated to native CLI connections.
fn permission_app(dir: &Path, selected_denial: bool) -> String {
    yinz_integration_tests::test_env::init();
    let mode = if selected_denial {
        "permission-selected"
    } else {
        "permission-peer"
    };
    let root = yinz_test_support::stage_sdk_peer(
        dir,
        mode,
        r#"permissions "RunCommands" "ReadApplicationState" "ChangeApplicationState""#,
    );
    std::fs::create_dir(root.join("static")).unwrap();
    std::fs::write(
        root.join("static/app.js"),
        "export const selected = 'permission-app';",
    )
    .unwrap();
    format!("file:{}", root.join("plugin.kdl").display())
}

fn assert_permission_site(addr: SocketAddr) {
    for (path, marker) in [
        ("/", "selected permission app"),
        ("/login", "selected permission login"),
    ] {
        let reply = fetch(addr, "GET", path, "");
        assert_page(&reply);
        assert!(reply.text().contains(marker), "{reply}");
        assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
        let head = fetch(addr, "HEAD", path, "");
        assert_page(&head);
        assert!(head.body.is_empty());
    }
    let asset = fetch(addr, "GET", "/static/app.js", "");
    assert_eq!(asset.status, 200);
    assert_eq!(asset.text(), "export const selected = 'permission-app';");
}

#[test]
fn web_startup_permission_peer_denial_keeps_public_site_bearer_and_push() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    let dir = private_data();
    set(dir.path());
    let url = permission_app(dir.path(), false);
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_timezone(Some("America/Chicago"))
        .with_config(&format!(
            "mirror_session false\nweb {{ enabled true; port 0; plugin {url:?}; }}"
        ))
        .start();
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", "selected permission app");
    assert_permission_site(addr);
    let initial = records
        .values
        .wait_until("selected app ready", default_timeout(), |rows| {
            rows.iter()
                .find_map(|r| r.application.as_ref().filter(|s| s.ready()).cloned())
        });
    let token = login(addr);
    let mut key = [0; 65];
    key[0] = 4;
    let push = serde_json::json!({"endpoint":"https://fcm.googleapis.com/yinz-141-permission", "keys":{"p256dh":URL_SAFE_NO_PAD.encode(key), "auth":URL_SAFE_NO_PAD.encode([0;16])}}).to_string();
    assert_eq!(
        call(addr, "POST", "/api/push", Some(&token), &push).status,
        200
    );
    let subscription = std::fs::read(dir.path().join("web/push.json")).unwrap();
    let peer = session.attach_client_with_timezone(TERMINAL_SIZE, Some("Asia/Kolkata"));
    peer.wait_until("peer deferred handled denial", |g| {
        g.contains("permission-denied") && !g.contains("Plugin permissions")
    });
    assert_permission_site(addr);
    let after = records.values.wait_until(
        "same selected publication after peer denial",
        default_timeout(),
        |rows| {
            rows.iter().find_map(|r| {
                r.application
                    .as_ref()
                    .filter(|s| s.ready() && s.generation == initial.generation)
                    .cloned()
            })
        },
    );
    assert_eq!(
        (after.target, after.load, after.attempts, after.failure),
        (initial.target, initial.load, initial.attempts, None)
    );
    assert_eq!(
        call(addr, "GET", "/api/session", Some(&token), "").status,
        200
    );
    let authenticated = call(addr, "GET", "/api/probe", Some(&token), "");
    assert_eq!(authenticated.status, 200);
    assert_eq!(authenticated.text(), "selected authenticated app");
    assert_eq!(
        std::fs::read(dir.path().join("web/push.json")).unwrap(),
        subscription
    );
    peer.quit();
    session.quit();
    records.empty();
}

#[test]
fn web_startup_permission_selected_denial_is_private_and_recovers() {
    let dir = private_data();
    set(dir.path());
    let url = permission_app(dir.path(), true);
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    let addr = records.serving(session.session_name());
    let root = dir.path().join("permission-selected");
    wait_http("selected app observed a fixed denial", || {
        root.join("denied").exists()
    });
    assert!(!session.snapshot().contains("Plugin permissions"));
    for method in ["GET", "HEAD"] {
        for path in ["/", "/login"] {
            let reply = fetch(addr, method, path, "");
            assert_eq!(reply.status, 503);
            assert!(!reply.text().contains("ReadFiles"));
            assert!(!reply.text().contains(&dir.path().display().to_string()));
            if method == "HEAD" {
                assert!(reply.body.is_empty());
            }
        }
    }
    let path = root.join("plugin.kdl");
    let manifest = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        path,
        manifest.replace("permissions ", "permissions \"ReadFiles\" "),
    )
    .unwrap();
    configured_operation(&session, yinz_types::cli::PluginOperation::Reload, &url);
    wait_public(addr, "/", "selected permission app");
    assert_permission_site(addr);
    session.quit();
    records.empty();
}

#[test]
fn web_agents_annotations_http() {
    use yinz_types::data::LayoutInfo;
    yinz_integration_tests::test_env::init();
    let dir = private_data();
    set(dir.path());
    let run = seed_retained_run(dir.path(), "retained-session", 1);
    let (_, url) = stage_site(dir.path(), "annotations");
    let layout = r##"layout {
        pane metadata=r#"{"swamp.issue":{"id":"SW<&347","audit":"selected-private-1897"},"other.secret":{"audit":"unselected-private-4209"}}"#
    }"##;
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_layout(LayoutInfo::Stringified(layout.into()))
        .with_config(&format!("web {{ enabled true; port 0; plugin {url:?}; }}"))
        .start();
    let terminal = session.expect_pty_spawn();
    terminal.output(b"ANNOTATION FIXTURE READY\r\n");
    session.wait_until("tagged pane rendered", |grid| {
        grid.contains("ANNOTATION FIXTURE READY")
    });
    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    let token = login(addr);
    report_codex_session_start(&session, terminal.terminal_id());
    let check_private = |body: &str| {
        for marker in [
            "pane_annotations",
            "pane_annotation_keys",
            "swamp.issue",
            "other.secret",
            "selected-private-1897",
            "unselected-private-4209",
        ] {
            assert!(!body.contains(marker), "unexpected {marker} in response");
        }
    };
    let read = |path: &str| {
        let reply = call(addr, "GET", path, Some(&token), "");
        assert_eq!(reply.status, 200, "{reply}");
        check_private(reply.text());
        reply.json()
    };
    wait_http("reported agent appears in configured list", || {
        read("/api/agents")["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["ref"]["session_id"] == "web-native")
    });
    let list = read("/api/agents");
    let row = &list["agents"][0];
    let id = row["id"].as_str().unwrap();
    let href = format!("#/a/{}?run=codex%3Aweb-native", id.replace(':', "%3A"));
    assert_eq!(
        row["ref"],
        serde_json::json!({"id":id,"kind":"codex","session_id":"web-native"})
    );
    assert_eq!(row["tab_group_session"], session.session_name());
    assert_eq!(row["run"], run.id);
    assert_eq!(row["timeline_href"], format!("{href}&tab=timeline"));
    assert_eq!(row["badges"][0]["text"], "SW<&347");
    assert!(row["html"].as_str().unwrap().contains("SW&lt;&amp;347"));
    let mut public = row.clone();
    public.as_object_mut().unwrap().remove("copies");
    public.as_object_mut().unwrap().remove("html");
    assert_eq!(row["copies"]["source_row"], public);
    assert_eq!(row["copies"]["list"][0], public);
    assert_eq!(row["copies"]["vector"][0], public);
    let page = read(&query("/api/history", &[("run", &run.id), ("agent", id)]));
    assert_eq!(page["live"]["ref"], row["ref"]);
    assert!(page["header_html"].as_str().unwrap().contains(&format!(
        "href=\"{href}&amp;tab=timeline\">SW&lt;&amp;347</a>"
    )));
    for path in [
        query("/api/history", &[("run", &run.id)]),
        query("/api/hit", &[("run", &run.id), ("revision", "1")]),
    ] {
        let stored = read(&path);
        assert!(stored["live"].is_null());
        assert!(!stored["header_html"].as_str().unwrap().contains("SW&lt;"));
    }
    for path in [
        "/api/agents?pane_annotation_keys=other.secret",
        "/api/history?run=run&pane_annotation_keys=other.secret",
    ] {
        assert_eq!(
            call(addr, "GET", path, Some(&token), "").error_code(400),
            "invalid"
        );
    }
    for path in ["/", "/login"] {
        let reply = fetch(addr, "GET", path, "");
        assert_page(&reply);
        check_private(reply.text());
        assert!(!reply.text().contains("SW&lt;"));
    }
    session.quit();
    records.empty();
}

#[test]
fn legacy_scheme_web_url_refusal() {
    let dir = private_data();
    set(dir.path());
    let script = dir.path().join("old.scm");
    let source = b"(error \"unexpected web execution\")";
    std::fs::write(&script, source).unwrap();
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config(&format!(
            "web {{ enabled true; port 0; plugin \"file:{}\"; }}",
            script.display()
        ))
        .start();
    let terminal = claim_first_terminal_and_wait_for_prompt(&session);
    terminal.output(b"WEB REFUSED TERMINAL READY\r\n");
    session.wait_until("terminal usable after web refusal", |g| {
        g.contains("WEB REFUSED TERMINAL READY")
    });
    let log = std::fs::read_to_string(yinz_integration_tests::test_env::log_file_path()).unwrap();
    for expected in ["resolve web plugin", "old.scm", "Scheme", "plugin.kdl"] {
        assert!(log.contains(expected), "{log}");
    }
    assert!(!log.contains("unexpected web execution"));
    let running = yinz_client::store_client::plugin_request(
        &session.session_target(),
        yinz_types::cli::PluginRequest {
            operation: yinz_types::cli::PluginOperation::List,
            target: None,
            configuration: None,
            fallback: None,
            candidates: vec![],
            caller: None,
        },
    )
    .unwrap();
    assert!(
        running
            .plugins
            .iter()
            .all(|p| !matches!(p.location.as_str(), "web" | "yinz:web")
                && !p.location.contains("old.scm")),
        "{running:?}"
    );
    let listeners = dir.path().join("web/listeners");
    assert!(!listeners.exists() || std::fs::read_dir(listeners).unwrap().next().is_none());
    session.quit();
    assert_eq!(std::fs::read(script).unwrap(), source);
}

fn append_reply(dir: &Path, run: &agent_proto::agents::AgentRun) {
    use agent_proto::{agents::rows, store};
    let mut newer = run.entries[0].clone();
    newer.revision = 2;
    newer.created_at_ms = Some(175);
    newer.text = "A newer assistant reply".into();
    yinz_storage::data_access::DataAccess::sqlite(dir)
        .plugin_data()
        .apply(
            store::SHARED,
            &[rows::entry_mutation(&run.id, &run.host_id, &newer)],
        )
        .unwrap();
}

#[test]
fn web_section_action_routes_matching_ids_and_drafts_only_the_selected_reply() {
    use serde_json::{json, Value};
    let panes = Panes::install(&[]);
    let dir = private_data();
    set(dir.path());
    let (_, lab) = stage_section_plugin(dir.path(), "issues");
    let (_, rival) = stage_section_plugin(dir.path(), "rival");
    let (mut session, records) =
        action_session(dir.path(), &panes, &[(&lab, "lab"), (&rival, "rival")]);
    let terminal = panes.shell();
    let addr = records.serving(session.session_name());
    wait_sections(addr, &["lab", "rival"]);
    let token = login(addr);
    let run = seed_retained_run(
        dir.path(),
        session.session_name(),
        terminal.terminal_id().get(),
    );
    report_codex_session_start(&session, terminal.terminal_id());
    let list = || call_ok(addr, "GET", "/api/agents", &token, "")["agents"][0].clone();
    wait_http("both publishers on the live conversation", || {
        list()["plugin_cards"]
            .as_array()
            .is_some_and(|cards| cards.len() == 6 && cards[0]["action"].is_object())
    });
    let row = list();
    let history = || {
        call_ok(
            addr,
            "GET",
            &query(
                "/api/history",
                &[("run", &run.id), ("agent", row["id"].as_str().unwrap())],
            ),
            &token,
            "",
        )
    };
    let first = history();
    let select = |groups: &Value, section: &str| {
        groups
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["section"] == section && g["id"] == "issue")
            .unwrap()
            .clone()
    };
    let endpoint = |section: &str| format!("/api/plugins/{section}/yinz-agent-action");
    let post = |section: &str, body: &Value| {
        call(
            addr,
            "POST",
            &endpoint(section),
            Some(&token),
            &body.to_string(),
        )
    };
    let comments = |section: &str| {
        call_ok(
            addr,
            "GET",
            &format!("/api/plugins/{section}/comments"),
            &token,
            "",
        )
    };
    let tab = |section: &str| select(&row["plugin_cards"], section)["inspector"].clone();
    assert_eq!(tab("lab")["label"], "Lab");
    assert_eq!(tab("rival")["label"], "Rival");
    assert_ne!(tab("lab")["publisher"], tab("rival")["publisher"]);
    for owner in ["lab", "rival"] {
        assert!(first["plugin_timeline"]["inspectors"]
            .as_array()
            .unwrap()
            .contains(&tab(owner)["version"]));
    }
    let card = |section: &str| select(&row["plugin_cards"], section)["action"]["selection"].clone();
    let event = |section: &str| {
        select(&first["plugin_timeline"]["notes"], section)["events"][0]["action"]["selection"]
            .clone()
    };
    assert_eq!(
        call(
            addr,
            "POST",
            &endpoint("lab"),
            None,
            &event("lab").to_string()
        )
        .status,
        401
    );
    append_reply(dir.path(), &run);
    assert!(history()["events"]
        .to_string()
        .contains("A newer assistant reply"));
    for (owner, other) in [("lab", "rival"), ("rival", "lab")] {
        let reply = post(owner, &card(owner));
        assert_eq!(reply.status, 200, "{reply}");
        let delivered = reply.json();
        assert_eq!(delivered["section"], owner);
        assert_eq!(delivered["conversation"], "web-native");
        assert_eq!(delivered["action"], "inspect");
        assert!(delivered["client"].is_number());
        assert_eq!(post(other, &card(owner)).status, 409);
        let mut selected = event(owner);
        assert_eq!(post(other, &selected).status, 409);
        let draft = post(owner, &selected);
        assert_eq!(draft.status, 200, "{draft}");
        assert_eq!(draft.json()["comment_draft"], run.entries[0].text);
        assert_eq!(comments(owner), json!([]));
        selected["event"]["revision"] = json!(2);
        assert_eq!(post(owner, &selected).status, 409);
        selected["event"]["revision"] = json!(1);
        selected["comment"] = json!(format!("Edited for {owner}"));
        assert_eq!(post(owner, &selected).status, 200);
        assert_eq!(
            comments(owner),
            json!([{"run":run.id,"revision":1,"comment":selected["comment"]}])
        );
    }
    call_ok(addr, "POST", "/api/plugins/lab/replace-card", &token, "{}");
    assert_eq!(post("lab", &card("lab")).status, 409);
    assert_eq!(post("lab", &event("lab")).status, 409);
    assert_eq!(post("rival", &event("rival")).status, 200);
    let fresh = select(&list()["plugin_cards"], "lab");
    assert_ne!(fresh["inspector"]["version"], tab("lab")["version"]);
    assert_eq!(post("lab", &fresh["action"]["selection"]).status, 200);
    configured_operation(&session, yinz_types::cli::PluginOperation::Reload, &lab);
    wait_http("the reloaded publisher's new mapping", || {
        list()["plugin_cards"].as_array().is_some_and(|cards| {
            cards.iter().any(|card| {
                card["section"] == "lab" && card["registration"] != fresh["registration"]
            })
        })
    });
    let reloaded = select(&list()["plugin_cards"], "lab");
    assert_eq!(reloaded["inspector"]["publisher"], tab("lab")["publisher"]);
    assert_ne!(
        reloaded["inspector"]["version"],
        fresh["inspector"]["version"]
    );
    assert_eq!(post("lab", &fresh["action"]["selection"]).status, 409);
    session.quit();
    records.empty();
}

/// Hooks of a provider that Yinz does not know, in one pane.
struct QuestionHooks {
    dir: PathBuf,
    requests: std::fs::File,
}

impl QuestionHooks {
    fn new(root: &Path, name: &str) -> Self {
        let dir = root.join(name);
        std::fs::create_dir(&dir).unwrap();
        let requests = dir.join("requests");
        nix::unistd::mkfifo(&requests, nix::sys::stat::Mode::S_IRWXU).unwrap();
        // Open for reading as well, so that opening it waits for nobody.
        let requests = std::fs::File::options()
            .read(true)
            .write(true)
            .open(requests)
            .unwrap();
        Self { dir, requests }
    }

    /// The pane's process. It starts `yinz agent question` or `yinz agent permission` for each
    /// conversation in `requests`.
    /// `environment` is for the panes of the broker fixture, which is not where a real one is.
    fn script(&self, environment: &str) -> String {
        format!(
            r#"cd '{dir}' || exit 1
{environment}
exec 3<> requests
echo "$YINZ_PANE_ID" > id.new && mv id.new id
while read -r verb name conversation <&3; do
  (
    '{yinz}' agent "$verb" --kind my-agent --conversation "$conversation" \
      < "$name.json" > "$name.out" 3<&- &
    echo $! > "$name.pid"
    wait $!
    echo $? > "$name.status"
    mv "$name.status" "$name.done"
  ) &
done"#,
            dir = self.dir.display(),
            yinz = std::env::var("YINZ_TEST_WORKER_BINARY").unwrap(),
        )
    }

    fn wait_for(&self, file: &str) -> String {
        let deadline = std::time::Instant::now() + default_timeout();
        let path = self.dir.join(file);
        while !path.exists() {
            assert!(std::time::Instant::now() < deadline, "no {path:?}");
            std::thread::park_timeout(Duration::from_millis(20));
        }
        std::fs::read_to_string(path).unwrap().trim().to_owned()
    }

    fn terminal_id(&self) -> TerminalId {
        TerminalId::new(self.wait_for("id").parse().unwrap())
    }

    fn ask(&mut self, name: &str, conversation: &str) {
        let group = serde_json::json!({"questions":[{
            "id":"color","header":"Color","question":format!("Which color for {name}?"),
            "options":[{"label":"Red"},{"label":"Blue","description":"cool"}],
            "custom":true
        }]});
        self.start("question", name, conversation, &group);
    }

    /// The tool has the name of the request, which tells one from another.
    fn ask_for_tool(&mut self, name: &str, conversation: &str, input: &serde_json::Value) {
        let tool = serde_json::json!({"tool":name,"input":input});
        self.start("permission", name, conversation, &tool);
    }

    fn start(&mut self, verb: &str, name: &str, conversation: &str, input: &serde_json::Value) {
        std::fs::write(self.dir.join(format!("{name}.json")), input.to_string()).unwrap();
        writeln!(self.requests, "{verb} {name} {conversation}").unwrap();
    }

    fn outcome(&self, name: &str) -> (String, serde_json::Value) {
        let status = self.wait_for(&format!("{name}.done"));
        let output = std::fs::read(self.dir.join(format!("{name}.out"))).unwrap();
        (status, serde_json::from_slice(&output).unwrap_or_default())
    }

    fn kill(&self, name: &str) {
        let pid = self.wait_for(&format!("{name}.pid"));
        nix::sys::signal::kill(
            nix::unistd::Pid::from_raw(pid.parse().unwrap()),
            nix::sys::signal::Signal::SIGTERM,
        )
        .unwrap();
    }
}

#[expect(dead_code, reason = "only the broker's own tests check its cleanup")]
#[path = "../../../yinz-process/src/unit/broker_fixture.rs"]
mod broker_fixture;
use yinz_server::pty_host::{client, remote::session::ORPHAN_TIMEOUT_ENV};

/// The server, its web app, the panes, the broker of the other machine and the hook command are the
/// real ones. Only `ssh` is not: it leads to a broker on this machine.
#[test]
fn web_question_and_permission_of_a_plugin_agent_are_answered_locally_and_over_the_remote_broker() {
    use serde_json::json;
    use yinz_server::pty_host::remote::{
        broker::broker_socket_path, protocol::REMOTE_PROTOCOL_VERSION,
    };

    let root = tempfile::tempdir().unwrap();
    let mut local = QuestionHooks::new(root.path(), "local");
    let mut remote = QuestionHooks::new(root.path(), "remote");
    let dir = private_data();
    set(dir.path());
    let records = Records::new(dir.path().to_owned());
    let mut session = TestRunner::new(TERMINAL_SIZE)
        .with_data_dir(dir.path().to_owned())
        .with_config("web { enabled true; port 0; }")
        .start_with_plugin_server(&local.script(""));
    local.terminal_id();

    // The session's end waits for every other child of this process, so this one must end first,
    // also when the test fails.
    let mut machine = broker_fixture::Fixture::new();
    machine.request("600");
    let broker = broker_socket_path(
        &machine
            .path()
            .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR),
    );
    let endpoint = json!({
        "socket": broker, "protocol_version": REMOTE_PROTOCOL_VERSION, "yinz_version": "test",
    });
    let providers = yinz_integration_tests::test_env::init().join("provider-bin");
    yinz_test_support::write_warm_script(
        &providers.join("ssh"),
        &format!(
            r#"previous=
for arg; do
  [ "$arg" = --pty-broker ] && echo '{endpoint}' && exit
  [ "$previous" = -L ] && ln -s '{broker}' "${{arg%%:*}}" && exec sleep 600
  previous=$arg
done"#,
            broker = broker.display()
        ),
    );

    let pane = Action::NewTiledPane {
        direction: None,
        command: Some(yinz_types::input::command::RunCommandAction {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                remote.script(&format!(
                    "export YINZ_SOCKET_DIR='{}'",
                    machine.path().display()
                )),
            ],
            target: yinz_types::command::PaneTarget::ssh("build-box").unwrap(),
            ..Default::default()
        }),
        pane_name: None,
        near_current_pane: false,
        no_focus: true,
        borderless: None,
        tab_id: None,
    };
    let (exit, output) = session.run_actions_reporting(vec![pane]);
    assert_eq!(exit, 0, "{output}");

    let addr = records.serving(session.session_name());
    wait_public(addr, "/", r#"<div id="app"></div>"#);
    let token = login(addr);
    let find = |conversation: &str| {
        let rows = call_ok(addr, "GET", "/api/agents", &token, "");
        let row = rows["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["ref"]["session_id"] == conversation)
            .unwrap_or_else(|| panic!("{rows}"));
        (
            row["ref"].clone(),
            row["run"]
                .as_str()
                .unwrap_or_else(|| panic!("{row}"))
                .to_owned(),
        )
    };
    // What the timeline shows for the live agent.
    let live = |(agent, run): &(serde_json::Value, String)| {
        let id = agent["id"].as_str().unwrap();
        let path = query("/api/history", &[("run", run), ("agent", id)]);
        call_ok(addr, "GET", &path, &token, "")["live"].clone()
    };
    // A pane keeps the run of its last conversation until the archive names the new one's. Until
    // then an answer can be refused for its run, before its token is looked at.
    let own_run = |conversation: &str| yinz_types::agent::session_run_id("my-agent", conversation);
    let start = |terminal: TerminalId, conversation: &str| {
        report_session_start(&session, terminal, "my-agent", conversation);
        let run = own_run(conversation);
        let deadline = std::time::Instant::now() + default_timeout();
        loop {
            let (code, panes) =
                session.run_cli_action_reporting(yinz_cli::args::CliAction::ListPanes {
                    tab: false,
                    command: false,
                    state: false,
                    geometry: false,
                    all: true,
                    json: true,
                });
            assert_eq!(code, 0, "{panes}");
            let panes: Vec<serde_json::Value> = serde_json::from_str(&panes).unwrap();
            let agent = &panes
                .iter()
                .find(|pane| pane["is_plugin"] == false && pane["id"] == terminal.get())
                .unwrap()["agent"];
            if agent["run_id"] == run.as_str() {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "no {run}: {agent}");
            std::thread::park_timeout(Duration::from_millis(20));
        }
    };
    let opened = |conversation: &str, name: &str| {
        let text = format!("Which color for {name}?");
        let run = own_run(conversation);
        let deadline = std::time::Instant::now() + default_timeout();
        loop {
            let target = find(conversation);
            let live = live(&target);
            let (question, permission) = (&live["pending_question"], &live["pending_permission"]);
            if target.1 == run && question["questions"][0]["question"] == text.as_str() {
                return (target, question.clone());
            }
            if target.1 == run && permission["permission"]["name"] == name {
                return (target, permission.clone());
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{name}: {target:?} {live}"
            );
            std::thread::park_timeout(Duration::from_millis(20));
        }
    };
    let closed = |target: &(serde_json::Value, String)| {
        let deadline = std::time::Instant::now() + default_timeout();
        loop {
            let live = live(target);
            if live["pending_question"].is_null()
                && live["pending_permission"].is_null()
                && live["question_unavailable"] != true
            {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "still open: {live}");
            std::thread::park_timeout(Duration::from_millis(20));
        }
    };
    let submit = |(agent, run): &(serde_json::Value, String), submission: serde_json::Value| {
        let body = json!({"agent":agent,"run":run,"submission":submission});
        call(
            addr,
            "POST",
            "/api/agent/question/answer",
            Some(&token),
            &body.to_string(),
        )
    };
    let answer = |target: &(serde_json::Value, String),
                  question: &serde_json::Value,
                  choices: serde_json::Value| {
        let answers = json!([{"id":"color","choices":choices}]);
        submit(target, json!({"token":question["token"],"answers":answers}))
    };
    let decide =
        |target: &(serde_json::Value, String), request: &serde_json::Value, decision: &str| {
            submit(
                target,
                json!({"token":request["token"],"decision":decision}),
            )
        };

    for (hooks, name) in [(&mut local, "local"), (&mut remote, "remote")] {
        let terminal = hooks.terminal_id();
        let conversation = format!("{name}-first");
        start(terminal, &conversation);
        hooks.ask("answered", &conversation);
        let (target, question) = opened(&conversation, "answered");
        answer(&target, &question, json!([0, 1])).error_code(400);
        let reply = answer(&target, &question, json!([1]));
        assert_eq!(reply.json(), json!({"submitted":true}), "{name}: {reply}");
        assert_eq!(
            hooks.outcome("answered"),
            (
                "0".into(),
                json!({"outcome":"answered","answers":{"color":{"choices":["Blue"],"text":null}}})
            )
        );
        assert_eq!(
            answer(&target, &question, json!([1])).error_code(409),
            "question_closed"
        );
        closed(&target);

        // Answered in the terminal: the hook stops its command.
        hooks.ask("stopped", &conversation);
        let (target, question) = opened(&conversation, "stopped");
        hooks.kill("stopped");
        closed(&target);
        assert_eq!(
            answer(&target, &question, json!([1])).error_code(409),
            "question_closed"
        );

        // A tool is allowed or denied by a decision for that request, and by nothing else.
        let input = json!({"command":"rm -r build","options":[{"force":true}]});
        hooks.ask_for_tool("allowed", &conversation, &input);
        let (target, allowed) = opened(&conversation, "allowed");
        assert_eq!(allowed["permission"]["kind"], "tool");
        let shown = allowed["permission"]["input_preview"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(shown).unwrap(),
            input
        );
        answer(&target, &allowed, json!([0])).error_code(400);
        assert_eq!(
            decide(&target, &question, "allow").error_code(409),
            "question_closed"
        );
        let reply = decide(&target, &allowed, "allow");
        assert_eq!(reply.json(), json!({"submitted":true}), "{name}: {reply}");
        assert_eq!(
            hooks.outcome("allowed"),
            ("0".into(), json!({"outcome":"allowed"}))
        );
        closed(&target);

        hooks.ask_for_tool("denied", &conversation, &input);
        let (target, denied) = opened(&conversation, "denied");
        assert_eq!(
            decide(&target, &allowed, "allow").error_code(409),
            "question_closed"
        );
        let reply = decide(&target, &denied, "deny");
        assert_eq!(reply.json(), json!({"submitted":true}), "{name}: {reply}");
        assert_eq!(
            hooks.outcome("denied"),
            ("1".into(), json!({"outcome":"denied"}))
        );
        closed(&target);

        hooks.ask_for_tool("withdrawn", &conversation, &input);
        let (target, withdrawn) = opened(&conversation, "withdrawn");
        hooks.kill("withdrawn");
        closed(&target);
        assert_eq!(
            decide(&target, &withdrawn, "allow").error_code(409),
            "question_closed"
        );
        let (status, printed) = hooks.outcome("withdrawn");
        assert_ne!(status, "0");
        assert!(printed.is_null(), "{printed}");

        // The conversation in the pane decides which question is shown and can be answered.
        hooks.ask("replaced", &conversation);
        let (target, question) = opened(&conversation, "replaced");
        let replacement = format!("{name}-second");
        start(terminal, &replacement);
        hooks.ask("new", &replacement);
        let (new_target, new_question) = opened(&replacement, "new");
        assert_eq!(
            answer(&target, &question, json!([1])).error_code(409),
            "target_changed"
        );
        assert_eq!(
            answer(&new_target, &question, json!([1])).error_code(409),
            "question_closed"
        );
        let reply = answer(&new_target, &new_question, json!([0]));
        assert_eq!(reply.json(), json!({"submitted":true}), "{name}: {reply}");
        assert_eq!(hooks.outcome("new").0, "0");

        // The same holds for a permission.
        hooks.ask_for_tool("left", &replacement, &input);
        let (target, left) = opened(&replacement, "left");
        let last = format!("{name}-third");
        start(terminal, &last);
        hooks.ask_for_tool("current", &last, &input);
        let (new_target, current) = opened(&last, "current");
        assert_eq!(
            decide(&target, &left, "allow").error_code(409),
            "target_changed"
        );
        assert_eq!(
            decide(&new_target, &left, "allow").error_code(409),
            "question_closed"
        );
        let reply = decide(&new_target, &current, "allow");
        assert_eq!(reply.json(), json!({"submitted":true}), "{name}: {reply}");
        assert_eq!(hooks.outcome("current").0, "0");
        assert!(!hooks.dir.join("left.done").exists());
    }
    drop(machine);
    session.quit();
    records.empty();
}
