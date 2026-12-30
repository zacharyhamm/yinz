use crate::{col, keys, FakePtyHandle, GridSnapshot, Size, TestRunner, TestSession};
use yinz_ipc::ipc::{IpcReceiverWithContext, IpcRecv, ServerToClientMsg};
use yinz_types::agent::control::AgentResponse;

pub const TERMINAL_SIZE: Size = Size {
    cols: 120,
    rows: 24,
};
pub(crate) const PROMPT_TEXT: &str = "$ ";
pub const PROMPT: &[u8] = PROMPT_TEXT.as_bytes();

/// Whether the tab bar is showing no lone pane's id - the settled state whenever the tab does
/// not have exactly one pane wearing a title.
///
/// A tab down to one titled pane wears that pane's id (`Tab::lone_pane_id_marker`), so the bar
/// reads "[0] Tab #1" until whatever changed that - a split, a frame style with no titles -
/// reaches it. The bar is a plugin and renders a frame or two behind the grid, so a test that
/// only waits for the grid can snapshot the bar still wearing the marker, a race that looks
/// like a flake in whichever test hits it.
pub fn tab_bar_shows_no_lone_pane_id(grid_snapshot: &GridSnapshot) -> bool {
    grid_snapshot.tab_bar_line().is_some_and(|bar| {
        bar.contains('')
            && !bar
                .as_bytes()
                .windows(2)
                .any(|pair| pair[0] == b'[' && pair[1].is_ascii_digit())
    })
}

/// Other server messages can arrive before the control response.
#[track_caller]
pub fn agent_response(receiver: &mut IpcReceiverWithContext<ServerToClientMsg>) -> AgentResponse {
    loop {
        match receiver.recv_server_msg() {
            IpcRecv::Msg(ServerToClientMsg::AgentControl(response), _) => return response,
            IpcRecv::Msg(..) => continue,
            _ => panic!("agent response disconnected, malformed, or timed out"),
        }
    }
}

pub fn start_yinz() -> TestSession {
    TestRunner::new(TERMINAL_SIZE).start()
}

pub fn claim_first_terminal_and_wait_for_prompt(yinz: &TestSession) -> FakePtyHandle {
    let terminal = yinz.expect_pty_spawn();
    terminal.output(PROMPT);
    yinz.wait_until(
        "first terminal prompt rendered in loaded app",
        |grid_snapshot| {
            grid_snapshot.tab_bar_appears()
                && grid_snapshot.status_bar_appears()
                && grid_snapshot.prompt_at(col(2).row(2))
        },
    );
    terminal
}

pub const LAST_SCROLL_LINE: &str = "line40";

pub fn fill_pane_past_viewport(yinz: &TestSession) {
    let terminal = claim_first_terminal_and_wait_for_prompt(yinz);
    for line in 1..=40 {
        terminal.output(format!("line{line:02}\r\n").as_bytes());
    }
    yinz.wait_until("pane filled past its viewport", |grid_snapshot| {
        grid_snapshot.contains(LAST_SCROLL_LINE)
    });
}

pub fn split_right_and_wait_for_prompt(yinz: &TestSession) -> FakePtyHandle {
    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('r'));
    let terminal = yinz.expect_pty_spawn();
    terminal.output(PROMPT);
    yinz.wait_until("right terminal prompt rendered", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.prompt_at(col(62).row(2))
            && tab_bar_shows_no_lone_pane_id(grid_snapshot)
    });
    terminal
}

pub fn split_down_and_wait_for_prompt(yinz: &TestSession) -> FakePtyHandle {
    yinz.send_stdin(&keys::ctrl('p'));
    yinz.send_stdin(&keys::key('d'));
    let terminal = yinz.expect_pty_spawn();
    terminal.output(PROMPT);
    yinz.wait_until("lower terminal prompt rendered", |grid_snapshot| {
        grid_snapshot.status_bar_appears()
            && grid_snapshot.prompt_at(col(2).row(13))
            && tab_bar_shows_no_lone_pane_id(grid_snapshot)
    });
    terminal
}

/// Ask the session for its plugins until `ready` accepts them.
pub fn wait_for_plugins(
    yinz: &TestSession,
    what: &str,
    ready: impl Fn(&[yinz_types::cli::PluginStatus]) -> bool,
) -> Vec<yinz_types::cli::PluginStatus> {
    let deadline = std::time::Instant::now() + crate::default_timeout();
    loop {
        let plugins = yinz_client::store_client::plugin_request(
            &yinz.session_target(),
            yinz_types::cli::PluginRequest {
                operation: yinz_types::cli::PluginOperation::List,
                target: None,
                configuration: None,
                fallback: None,
                candidates: vec![],
                caller: None,
            },
        )
        .unwrap()
        .plugins;
        if ready(&plugins) {
            return plugins;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}: {plugins:#?}"
        );
        std::thread::yield_now();
    }
}
