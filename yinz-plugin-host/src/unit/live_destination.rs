use super::*;
use crate::plugin_map::PluginEnv;
use crate::yinz_exports::run_plugin_command;
use interprocess::local_socket::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yinz_bus::ServerInstruction;
use yinz_runtime::channels::{self, SenderWithContext};
use yinz_types::data::{
    ConnectToSession, PaneInfo, PermissionType, PluginCommand, SessionConnection,
};
use yinz_types::internal_ids::{ClientId, PluginId, TabId, TabNumber, TerminalId};

const ANSWER: Duration = Duration::from_secs(30);
/// Comes first, because the palette's footer can cut off the end of a refusal.
const RETRY: &str = "Try again or use Switch session.";
const PANE: PaneId = PaneId::Terminal(TerminalId::new(7));

fn listed(id: PaneId, position: usize, incarnation: Option<&str>) -> PaneListEntry {
    let mut pane_info = PaneInfo {
        id,
        ..Default::default()
    };
    pane_info.focus.is_selectable = true;
    PaneListEntry {
        pane_info,
        tab_id: TabId::new(3),
        tab_position: TabPosition::new(position),
        tab_name: "work".into(),
        tab_incarnation: incarnation.map(str::to_owned),
        pane_command: None,
        pane_cwd: None,
    }
}

fn json(panes: &[PaneListEntry]) -> ServerToClientMsg {
    ServerToClientMsg::Log {
        lines: serde_json::to_string_pretty(panes)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect(),
    }
}

/// Another session, whose server takes one request for its live panes.
pub(crate) struct Peer {
    pub(crate) name: String,
    socket: std::path::PathBuf,
    server: std::thread::JoinHandle<()>,
}

impl Peer {
    /// Run `ready` once the request has arrived, and then send `answer`, or never answer.
    pub(crate) fn start(
        sockets: &Path,
        answer: Option<ServerToClientMsg>,
        ready: impl FnOnce() + Send + 'static,
    ) -> Self {
        std::fs::create_dir_all(sockets).unwrap();
        let directory = tempfile::tempdir_in(sockets).unwrap();
        // A session's socket is directly in the socket directory.
        let name = format!(
            "{}-peer",
            directory.path().file_name().unwrap().to_str().unwrap()
        );
        let socket = sockets.join(&name);
        let listener = yinz_ipc::consts::ipc_bind(&socket).unwrap();
        let server = std::thread::spawn(move || {
            let stream = listener.accept().unwrap();
            stream.set_recv_timeout(Some(ANSWER)).unwrap();
            let mut sender = IpcSenderWithContext::<ServerToClientMsg>::new(stream);
            let mut receiver = sender.get_receiver::<ClientToServerMsg>().unwrap();
            let IpcRecv::Msg(
                ClientToServerMsg::Action {
                    action,
                    is_cli_client,
                    ..
                },
                _,
            ) = receiver.recv_client_msg()
            else {
                panic!("expected a request for the live panes");
            };
            assert!(is_cli_client);
            assert!(
                matches!(
                    action,
                    Action::ListPanes {
                        show_all: true,
                        output_json: true,
                        omit_commands: true,
                        ..
                    }
                ),
                "{action:?}"
            );
            ready();
            match answer {
                Some(answer) => sender.send_server_msg(answer).unwrap(),
                // Hold the connection open until the caller gives up.
                None => assert!(matches!(receiver.recv_client_msg(), IpcRecv::Eof)),
            }
        });
        Self {
            name,
            socket,
            server,
        }
    }

    pub(crate) fn finish(self) {
        self.server.join().unwrap();
        // Dropping the listener normally removes its socket.
        if self.socket.exists() {
            std::fs::remove_file(self.socket).unwrap();
        }
    }
}

/// A session that still has the tab `chosen`.
pub(crate) fn chosen_tab() -> ServerToClientMsg {
    json(&[listed(PANE, 4, Some("chosen"))])
}

/// Switch to tab 3 of a session whose server answers one request with `answer`, or never
/// answers it. Returns the command's error and what reached this session's server.
fn switch(
    pane_id: Option<PaneId>,
    answer: Option<ServerToClientMsg>,
) -> Result<SessionConnection, String> {
    let mut env = crate::test_env::test_env();
    let peer = Peer::start(env.paths.socket_dir(), answer, || {});
    let result = dispatch(&mut env, peer.name.clone(), pane_id);
    peer.finish();
    result
}

fn dispatch(
    env: &mut PluginEnv,
    session: String,
    pane_id: Option<PaneId>,
) -> Result<SessionConnection, String> {
    env.permissions
        .lock()
        .unwrap()
        .get_or_insert_default()
        .insert(PermissionType::ChangeApplicationState);
    let (to_server, server) = channels::unbounded();
    env.senders.to_server = Some(SenderWithContext::new(to_server));
    let received = std::thread::spawn(move || {
        // The sender goes away with the environment, so this ends when nothing was sent.
        match server.recv() {
            Ok((ServerInstruction::SwitchSession(connection, _, _), _)) => Some(connection),
            Ok((other, _)) => panic!("unexpected server instruction {other:?}"),
            Err(_) => None,
        }
    });
    let result = run_plugin_command(
        env,
        PluginCommand::SwitchSession(ConnectToSession {
            name: Some(session.into()),
            tab_position: Some(TabPosition::new(0)),
            pane_id,
            tab_incarnation: Some("chosen".into()),
            ..Default::default()
        }),
    );
    env.senders.to_server = None;
    let sent = received.join().unwrap();
    match result {
        Ok(_) => Ok(sent.expect("a successful switch reaches the server")),
        Err(error) => {
            assert!(sent.is_none(), "a refused switch must not reach the server");
            Err(format!("{error:#}"))
        },
    }
}

#[test]
fn live_destination_sends_the_tabs_live_position() {
    let answer = json(&[
        listed(PaneId::Plugin(PluginId::new(1)), 0, Some("other")),
        listed(PANE, 4, Some("chosen")),
    ]);
    let connection = switch(None, Some(answer)).unwrap();
    // The request named position 0, where another tab is now.
    assert_eq!(
        connection.tab_position,
        Some(TabNumber::try_from(TabPosition::new(4)).unwrap())
    );
    assert_eq!(connection.pane_id, None);
}

#[test]
fn live_destination_lists_a_tab_whose_panes_cannot_be_selected() {
    let mut only = listed(PANE, 2, Some("chosen"));
    only.pane_info.focus.is_selectable = false;
    let connection = switch(None, Some(json(&[only]))).unwrap();
    assert_eq!(
        connection.tab_position,
        Some(TabNumber::try_from(TabPosition::new(2)).unwrap())
    );
}

#[test]
fn live_destination_follows_a_pane_to_another_tab() {
    let mut grouped = listed(PANE, 5, Some("other"));
    // `PaneListEntry` itself cannot be read back with a pane group in it.
    grouped
        .pane_info
        .index_in_pane_group
        .insert(ClientId::new(1), 0);
    let answer = json(&[
        listed(PaneId::Terminal(TerminalId::new(2)), 1, Some("chosen")),
        grouped,
    ]);
    let connection = switch(Some(PANE), Some(answer)).unwrap();
    assert_eq!(
        connection.tab_position,
        Some(TabNumber::try_from(TabPosition::new(5)).unwrap())
    );
    assert_eq!(connection.pane_id, Some(PANE));
}

/// The palette says that Esc stops waiting, so the client must stay although the tab exists.
#[test]
fn live_destination_is_dropped_when_the_palette_request_is_cancelled() {
    for cancelled in [false, true] {
        let mut env = crate::test_env::test_env();
        let request = Arc::new(AtomicBool::new(true));
        env.palette_request = Some(request.clone());
        let peer = Peer::start(env.paths.socket_dir(), Some(chosen_tab()), move || {
            request.store(!cancelled, Ordering::Release);
        });
        let result = dispatch(&mut env, peer.name.clone(), None);
        peer.finish();
        match result {
            Ok(_) => assert!(!cancelled),
            Err(error) => {
                assert!(cancelled, "{error}");
                assert_eq!(error, "The session switch was cancelled");
            },
        }
    }
}

/// The replacement has the tab ID and position that were chosen.
#[test]
fn live_destination_refuses_a_replaced_tab() {
    for pane in [None, Some(PANE)] {
        let error = switch(pane, Some(json(&[listed(PANE, 0, Some("replacement"))]))).unwrap_err();
        assert!(
            error.starts_with("Tab no longer exists in session"),
            "{error}"
        );
    }
}

#[test]
fn live_destination_refuses_a_vanished_pane() {
    let chosen = || listed(PaneId::Terminal(TerminalId::new(2)), 0, Some("chosen"));
    let mut suppressed = listed(PANE, 0, Some("chosen"));
    suppressed.pane_info.focus.is_suppressed = true;
    let mut unselectable = listed(PANE, 0, Some("chosen"));
    unselectable.pane_info.focus.is_selectable = false;
    let same_number = listed(PaneId::Plugin(PluginId::new(7)), 0, Some("chosen"));
    for other in [
        listed(PaneId::Terminal(TerminalId::new(8)), 0, Some("chosen")),
        suppressed,
        unselectable,
        same_number,
    ] {
        let error = switch(Some(PANE), Some(json(&[chosen(), other]))).unwrap_err();
        assert!(
            error.starts_with("Pane no longer exists in session"),
            "{error}"
        );
    }
}

#[test]
fn live_destination_refuses_a_session_that_reports_no_incarnations() {
    let error = switch(None, Some(json(&[listed(PANE, 0, None)]))).unwrap_err();
    assert!(error.contains("older Yinz"), "{error}");
    // The palette's footer shows the first 72 columns in an 80-column terminal.
    assert!(error.starts_with("Use Switch session instead."), "{error}");
}

#[test]
fn live_destination_refuses_a_session_that_cannot_answer() {
    for (answer, reason) in [
        (
            ServerToClientMsg::LogError {
                lines: vec!["Timeout listing panes".into()],
            },
            "Timeout listing panes",
        ),
        (
            ServerToClientMsg::Log {
                lines: vec!["not JSON".into()],
            },
            "read the live panes",
        ),
    ] {
        let error = switch(None, Some(answer)).unwrap_err();
        assert!(error.starts_with(RETRY), "{error}");
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn live_destination_stops_waiting_for_a_silent_session() {
    let started = Instant::now();
    let error = switch(None, None).unwrap_err();
    assert!(error.starts_with(RETRY), "{error}");
    // The peer waits 30 seconds, so this ended at the confirmation deadline.
    assert!(started.elapsed() < ANSWER / 2, "{:?}", started.elapsed());
}

#[test]
fn live_destination_refuses_a_session_that_is_gone() {
    let mut env = crate::test_env::test_env();
    let error = dispatch(&mut env, "no-such-session".into(), None).unwrap_err();
    assert!(error.starts_with(RETRY), "{error}");
}

#[test]
fn live_destination_checks_this_session_with_its_own_screen() {
    for (incarnation, found) in [("chosen", true), ("replacement", false)] {
        let mut env = crate::test_env::test_env();
        env.server_session = crate::ServerSession::Fixed("here".into());
        let (to_screen, screen) = channels::unbounded();
        env.senders.to_screen = Some(SenderWithContext::new(to_screen));
        let answering = std::thread::spawn(move || {
            let Ok((
                ScreenInstruction::ListPanes {
                    show_all: true,
                    response_channel,
                },
                _,
            )) = screen.recv_timeout(ANSWER)
            else {
                return false;
            };
            response_channel
                .send(vec![listed(PANE, 6, Some(incarnation))])
                .unwrap();
            true
        });
        let session = env.server_session.current().to_string();
        let result = dispatch(&mut env, session, None);
        // An early rejection must also let the screen thread finish.
        env.senders.to_screen = None;
        assert!(
            answering.join().unwrap(),
            "expected a request for this session's panes, got {result:?}"
        );
        match result {
            Ok(connection) => {
                assert!(found);
                assert_eq!(
                    connection.tab_position,
                    Some(TabNumber::try_from(TabPosition::new(6)).unwrap())
                );
            },
            Err(error) => {
                assert!(!found, "{error}");
                assert!(error.starts_with("Tab no longer exists"), "{error}");
            },
        }
    }
}
