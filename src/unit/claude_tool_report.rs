use super::*;
use serde_json::{json, Value};
use std::fs;

#[test]
fn claude_reporter_delivers_pre_tool_use_before_writing_evidence() {
    warm_binary();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let listener = listener(root);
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
        within_deadline(|attempt| {
            // Evidence that an earlier attempt wrote must not count for this one.
            let tool_id = format!("{tool_id}-{attempt}");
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
            write_event_within_deadline(
                &mut child,
                &json!({
                    "hook_event_name": "PreToolUse", "session_id": "conversation",
                    "transcript_path": transcript, "tool_name": "Bash", "tool_use_id": tool_id,
                    "tool_input": {"command": "printf fixture"}
                })
                .to_string(),
            );

            let received = receive_report(&listener, &mut child);
            let mut delivered = None;
            if let Some((receiver, report)) = received {
                assert_eq!(report.event.unwrap().hook, "PreToolUse");
                if !acknowledge || accept_report(&receiver, report.report_id.clone()) {
                    delivered = Some(report.report_id);
                }
            }
            // Closing the connection without an acceptance leaves the report unacknowledged.
            let output = child.wait_with_output().unwrap();
            let log = fs::read_to_string(paths.log_file()).unwrap_or_default();
            let missing = |what: &str| Err(format!("{what}: {output:?}\n{log}"));
            if contended {
                // The reporter waits for the lock until its deadline.
                assert!(!output.status.success(), "{output:?}");
                assert!(!evidence.exists());
                lock.unlock().unwrap();
            }
            let Some(report_id) = delivered else {
                return missing("the session exchanged no report");
            };
            if contended {
                return match reported_total(&log, &report_id) {
                    Some((_, "ok")) => Ok(()),
                    // The held lock keeps every reporter alive until its deadline, so only its own
                    // record shows that it failed to report before then.
                    Some((total, _)) if total < DIAGNOSED_DEADLINE => {
                        panic!("an accepted report failed after {total:?}\n{log}")
                    },
                    _ => missing("the reporter did not finish reporting"),
                };
            }
            if acknowledge && !output.status.success() {
                return missing("the reporter did not exit by itself");
            }
            assert!(acknowledge || !output.status.success(), "{output:?}");
            let recorded = fs::read(&evidence).is_ok_and(|bytes| {
                let persisted: Value = serde_json::from_slice(&bytes).unwrap();
                persisted["calls"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|call| call["id"] == tool_id)
            });
            if !recorded {
                // A reporter that exits by itself has written its evidence.
                assert!(!output.status.success(), "no evidence: {output:?}\n{log}");
                return missing("the reporter wrote no evidence");
            }
            Ok(())
        });
    }
}

/// A reporter records a missed deadline up to ten milliseconds before it.
const DIAGNOSED_DEADLINE: Duration =
    yinz_agent_runtime::report::REPORT_DEADLINE.saturating_sub(Duration::from_millis(10));

/// The total time and outcome that the reporter of `report_id` recorded.
fn reported_total<'a>(log: &'a str, report_id: &str) -> Option<(Duration, &'a str)> {
    let line = log
        .lines()
        .find(|line| line.contains(report_id) && line.contains(" stage=total "))?;
    let (_, total) = line.split_once(" duration_us=")?;
    let (micros, outcome) = total.split_once(" outcome=")?;
    Some((Duration::from_micros(micros.parse().ok()?), outcome))
}
