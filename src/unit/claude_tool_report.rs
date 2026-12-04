use super::*;
use nix::poll::{poll, PollFd, PollFlags};
use serde_json::{json, Value};
use std::{fs, os::fd::AsFd};

#[test]
fn claude_reporter_delivers_pre_tool_use_before_writing_evidence() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let interprocess::local_socket::Listener::UdSocket(listener) = listener(root);
    let _supervisor = pane_routing::Supervisor::new(root, "report-test", 7);
    let claude = root.join("claude");
    yinz_test_support::write_warm_script(&claude, "\"$@\"\nexit $?");
    let transcript = root.join("transcript.jsonl");
    fs::File::create(&transcript).unwrap();
    let paths = yinz_runtime::RuntimePaths::resolve(&yinz_runtime::PathInputs {
        temp_dir: root.to_path_buf(),
        ..yinz_runtime::PathInputs::for_root(root)
    })
    .unwrap();
    yinz_runtime::shared::ensure_secure_dir(paths.tmp_dir()).unwrap();
    let lock = fs::File::create(paths.tmp_dir().join("claude-tool-calls.lock")).unwrap();
    let evidence = paths.tmp_dir().join("claude-tool-calls.json");

    for (contended, acknowledge, tool_id) in [
        (true, true, "call"),
        (false, true, "call"),
        (false, false, "unacknowledged"),
    ] {
        if contended {
            lock.lock().unwrap();
        }
        let base = command(root);
        let mut provider = Command::new(&claude);
        provider
            .arg(base.get_program())
            .args(base.get_args())
            .arg("--hook-json");
        for (key, value) in base.get_envs() {
            if let Some(value) = value {
                provider.env(key, value);
            } else {
                provider.env_remove(key);
            }
        }
        let mut child = provider
            .env("YINZ_PANE_REF", "abcdef012345")
            .env_remove("YINZ_REMOTE_PANE_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        write_event(
            &mut child,
            &json!({
                "hook_event_name": "PreToolUse", "session_id": "conversation",
                "transcript_path": transcript, "tool_name": "Bash", "tool_use_id": tool_id,
                "tool_input": {"command": "printf fixture"}
            })
            .to_string(),
        );

        let mut fds = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
        assert_eq!(
            poll(&mut fds, 5000u16).unwrap(),
            1,
            "report never reached the session"
        );
        let mut receiver =
            IpcReceiverWithContext::<ClientToServerMsg>::new(listener.accept().unwrap().into());
        receiver
            .set_recv_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let IpcRecv::Msg(ClientToServerMsg::AgentReport(report), _) = receiver.recv_client_msg()
        else {
            panic!("expected PreToolUse report");
        };
        assert_eq!(report.event.unwrap().hook, "PreToolUse");
        if acknowledge {
            receiver
                .get_sender::<ServerToClientMsg>()
                .unwrap()
                .send_server_msg(ServerToClientMsg::AgentReportAccepted {
                    report_id: report.report_id.clone(),
                })
                .unwrap();
        }
        drop(receiver);
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.success(),
            acknowledge && !contended,
            "{output:?}"
        );

        if contended {
            assert!(!evidence.exists());
            let log = fs::read_to_string(paths.log_file()).unwrap();
            assert!(
                log.lines().any(|line| line.contains(&report.report_id)
                    && line.contains("stage=total")
                    && line.ends_with("outcome=ok")),
                "{log}"
            );
            lock.unlock().unwrap();
        } else {
            let persisted: Value = serde_json::from_slice(&fs::read(&evidence).unwrap()).unwrap();
            assert!(persisted["calls"]
                .as_array()
                .unwrap()
                .iter()
                .any(|call| call["id"] == tool_id));
        }
    }
}
