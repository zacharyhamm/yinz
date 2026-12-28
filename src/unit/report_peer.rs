use super::*;
use yinz_agent_runtime::report::REPORT_DEADLINE;

#[test]
fn a_missed_deadline_retries_until_the_first_complete_report() {
    let mut attempts = Vec::new();
    retry_late_reporters(|number| {
        attempts.push(number);
        match number {
            0 => Err(("before connect".into(), REPORT_DEADLINE)),
            1 => Err((
                "before acceptance".into(),
                REPORT_DEADLINE + Duration::from_millis(1),
            )),
            _ => Ok(()),
        }
    });
    assert_eq!(attempts, [0, 1, 2]);
}

#[test]
#[should_panic(expected = "before its deadline: invalid report")]
fn a_fast_reporter_failure_is_never_retried() {
    retry_late_reporters(|_| Err(("invalid report".into(), Duration::ZERO)));
}

#[test]
fn a_standalone_hook_cut_off_by_its_watchdog_can_retry() {
    use std::os::unix::process::ExitStatusExt;
    let mut completed = false;
    retry_late_reporters(|number| {
        let output = std::process::Output {
            status: std::process::ExitStatus::from_raw(if number == 0 { 1 << 8 } else { 0 }),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        let result = check_standalone_hook("accepted", output);
        completed = number == 1 && result.is_ok();
        result.map_err(|error| (error, REPORT_DEADLINE))
    });
    assert!(completed);
}

fn send_observer_report(
    path: &std::path::Path,
    session: &str,
) -> (String, IpcReceiverWithContext<ServerToClientMsg>) {
    use yinz_types::{
        agent::{report::AgentReport, AgentEvent},
        data::PaneId,
        internal_ids::{ProcessId, TerminalId},
    };
    let mut sender = yinz_ipc::ipc::IpcSenderWithContext::<ClientToServerMsg>::new(
        yinz_ipc::consts::ipc_connect(path).unwrap(),
    );
    let id = uuid::Uuid::new_v4().to_string();
    let pane = TerminalId::new(7);
    let raw = serde_json::json!({"hook_event_name": "Stop", "session_id": session}).to_string();
    sender
        .send_client_msg(ClientToServerMsg::AgentReport(AgentReport {
            report_id: id.clone(),
            pane_id: PaneId::Terminal(pane),
            state: AgentReportState::Unchanged,
            event: Some(AgentEvent::from_hook(
                "claude",
                pane,
                &serde_json::from_str(&raw).unwrap(),
                raw,
            )),
            trace: false,
            process_id: ProcessId::new(42),
            kind: "claude".into(),
        }))
        .unwrap();
    (id, sender.get_receiver().unwrap())
}

fn assert_accepted((id, mut reporter): (String, IpcReceiverWithContext<ServerToClientMsg>)) {
    let deadline = Instant::now() + Duration::from_secs(30);
    assert!(
        matches!(reporter.recv_server_msg_until(deadline), IpcRecv::Msg(ServerToClientMsg::AgentReportAccepted {report_id}, _) if report_id == id)
    );
}

#[test]
fn a_repeat_confirmation_is_suppressed_only_after_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let listener = listener(dir.path());
    let path = dir
        .path()
        .join(&*yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR)
        .join("report-test");
    let refused = yinz_test_support::Watched::new(false);
    let accepted = std::sync::Mutex::new(None);
    let take = || {
        ReportPeer::take(
            IpcReceiverWithContext::new(listener.accept().unwrap()),
            &refused,
            &accepted,
        )
    };
    drop(send_observer_report(&path, "one"));
    assert!(take().is_none());
    for (id, session, delivered) in [
        ("retry", "one", true),
        ("repeat", "one", false),
        ("next", "two", true),
    ] {
        let reply = send_observer_report(&path, session);
        assert_eq!(take().is_some(), delivered, "{id}");
        assert_accepted(reply);
    }
}

#[test]
fn the_observer_gets_its_reply_before_the_test_waits_for_the_hook() {
    let dir = tempfile::tempdir().unwrap();
    let peer = ReportPeer::new(dir.path());
    // Another reporter is still writing its frame. Keep it open until the reply arrives.
    let _stalled = yinz_ipc::consts::ipc_connect(&peer.socket).unwrap();
    assert_accepted(send_observer_report(&peer.socket, "one"));
    assert_eq!(peer.receive().hook.hook_event_name(), "Stop");
}
