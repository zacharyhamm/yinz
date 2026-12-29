use super::*;
use std::time::Duration;

async fn assert_reporter_times_out(read_input: bool) {
    let root = tempfile::tempdir().unwrap();
    let reporter = root.path().join("reporter");
    let pid_file = root.path().join("pid");
    let received = root.path().join("received");
    yinz_test_support::write_warm_script(
        &reporter,
        &format!(
            "printf '%s' \"$$\" > \"$YINZ_TEST_REPORT_PID\"\n{}\nexec sleep 60\n",
            if read_input {
                "cat > \"$YINZ_TEST_REPORT_OUTPUT\""
            } else {
                ":"
            }
        ),
    );
    let env = HashMap::from([
        (
            "YINZ_TEST_REPORT_PID".into(),
            pid_file.to_str().unwrap().into(),
        ),
        (
            "YINZ_TEST_REPORT_OUTPUT".into(),
            received.to_str().unwrap().into(),
        ),
    ]);
    // Exceed pipe capacity so a reporter ignoring stdin stalls write_all, not just wait.
    let raw = vec![b'x'; if read_input { 128 } else { 4 * 1024 * 1024 }];
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        crate::forward(&reporter, &env, &raw),
    )
    .await;
    let pid = std::fs::read_to_string(pid_file)
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let reaped = nix::sys::wait::waitpid(
        nix::unistd::Pid::from_raw(pid as i32),
        Some(nix::sys::wait::WaitPidFlag::WNOHANG),
    );
    if reaped == Ok(nix::sys::wait::WaitStatus::StillAlive) {
        assert_bridge_child_stopped(pid).await;
    }
    let error = result
        .expect("hook forwarding remained blocked")
        .unwrap_err();
    assert!(
        error.to_string().contains("timed out forwarding"),
        "{error:#}"
    );
    assert_eq!(
        reaped,
        Err(nix::errno::Errno::ECHILD),
        "the timed-out reporter must be reaped"
    );
    if read_input {
        assert_eq!(std::fs::read(received).unwrap(), raw);
    }
}

#[tokio::test]
async fn hook_forward_timeout_covers_a_reporter_ignoring_stdin() {
    assert_reporter_times_out(false).await;
}

#[tokio::test]
async fn hook_forward_timeout_covers_a_reporter_that_never_exits() {
    assert_reporter_times_out(true).await;
}

#[tokio::test]
async fn hook_forward_preserves_input_and_success() {
    let root = tempfile::tempdir().unwrap();
    let reporter = root.path().join("reporter");
    let received = root.path().join("received");
    yinz_test_support::write_warm_script(&reporter, "cat > \"$YINZ_TEST_REPORT_OUTPUT\"");
    let env = HashMap::from([(
        "YINZ_TEST_REPORT_OUTPUT".into(),
        received.to_str().unwrap().into(),
    )]);
    let raw = br#"{"hook_event_name":"StopFailure","session_id":"selected"}"#;
    crate::forward(&reporter, &env, raw).await.unwrap();
    assert_eq!(std::fs::read(received).unwrap(), raw);
}

#[tokio::test]
async fn native_report_survives_archive_failure_and_stall_without_checkpointing() {
    for (event, fail) in [
        ("Stop", "exit 1"),
        ("PermissionRequest", "read release < gate"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("transcript");
        let position = root.path().join("position");
        let reporter = root.path().join("reporter");
        let output = root.path().join("delivered");
        let text = "x".repeat(1024 * 1024);
        let record = json!({"type":"response_item","payload":{"type":"message","role":"assistant",
            "content":[{"type":"output_text","text":text}]}});
        std::fs::write(&path, format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"s\"}}}}\n{{\"type\":\"turn_context\",\"payload\":{{\"turn_id\":\"t\"}}}}\n{record}\n"
        )).unwrap();
        let hook = json!({"session_id":"s","turn_id":"t","hook_event_name":event,
            "transcript_path":path})
        .to_string();
        assert!(Command::new("mkfifo")
            .arg(root.path().join("gate"))
            .status()
            .unwrap()
            .success());
        yinz_test_support::write_warm_script(&reporter, &format!(
            "cd '{}' || exit 2\ncat > current\ncat current >> delivered\nprintf '\\n' >> delivered\nif grep -q MessageDisplay current; then {fail}; fi",
            root.path().display()));
        let env = HashMap::new();
        let deliver = |budget| {
            forward_reports(
                &reporter,
                &env,
                &hook,
                None,
                Some(&position),
                std::time::Instant::now() + budget,
            )
        };
        tokio::time::timeout(
            Duration::from_secs(2),
            deliver(yinz_agent_runtime::report::REPORT_DEADLINE / 2),
        )
        .await
        .expect("archive used the native report's reserved time")
        .unwrap();
        let read = || {
            std::fs::read_to_string(&output)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>()
        };
        // The first child rejects or stalls. No later archive batch may run.
        let reports = read();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0]["index"], 0);
        assert_eq!(reports[1]["hook_event_name"], event);
        assert!(!position.exists());

        yinz_test_support::write_warm_script(
            &reporter,
            &format!(
                "cat >> '{}'\nprintf '\\n' >> '{}'",
                output.display(),
                output.display()
            ),
        );
        deliver(Duration::from_secs(10)).await.unwrap();
        let reports = read();
        assert_eq!(reports[2], reports[0]);
        assert_eq!(reports.last().unwrap()["hook_event_name"], event);
        let recovered: String = reports[2..reports.len() - 1]
            .iter()
            .map(|v| v["delta"].as_str().unwrap())
            .collect();
        assert_eq!(recovered, text);
        assert!(position.exists());
    }
}

#[tokio::test]
async fn archive_delivery_relays_display_and_interrupt_while_reporter_is_blocked() {
    let root = tempfile::tempdir().unwrap();
    let entered = root.path().join("entered");
    let release = root.path().join("release");
    let done = root.path().join("done");
    assert!(Command::new("mkfifo")
        .args([&entered, &release, &done])
        .status()
        .unwrap()
        .success());
    use tokio::io::AsyncReadExt;
    let pipe = tokio::net::unix::pipe::OpenOptions::new();
    let mut entered = pipe.open_receiver(entered).unwrap();
    let mut done = pipe.open_receiver(done).unwrap();
    let mut unblock = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release)
        .unwrap();
    let reporter = root.path().join("reporter");
    yinz_test_support::write_warm_script(
        &reporter,
        &format!(
            r#"cd '{}' || exit 2
cat > current
cat current >> delivered
printf '\n' >> delivered
if grep -q '"index":0' current; then
    printf x > entered
    read released < release || exit 1
    touch released
fi
if grep -q '"final":true' current; then printf y > done; fi"#,
            root.path().display()
        ),
    );
    let mut registration = registration(root.path(), "aaaaaaaaaaaa");
    registration
        .conversations
        .replace(loaded_conversations(&registration, &["selected"]));
    registration.reporter = Some(reporter);
    let (client, relay_stream) = tokio::net::UnixStream::pair().unwrap();
    let (backend, server) = tokio::io::duplex(16384);
    let serve = async {
        let ui = tokio_tungstenite::accept_async(relay_stream).await.unwrap();
        relay(ui, backend, &registration, Path::new("/usr/bin/true"))
            .await
            .unwrap();
    };
    let scenario = async {
        let (client, server) = tokio::join!(
            tokio_tungstenite::client_async("ws://localhost", client),
            tokio_tungstenite::accept_async(server)
        );
        let (mut ui, _) = client.unwrap();
        let mut daemon = server.unwrap();
        let start = Message::text(
            r#"{"method":"turn/started","params":{"threadId":"selected","turn":{"id":"t"}}}"#,
        );
        daemon.send(start.clone()).await.unwrap();
        assert_eq!(ui.next().await.unwrap().unwrap(), start);
        let text = "x".repeat(1024 * 1024);
        let item = Message::text(
            json!({"method":"item/completed","params":{
            "threadId":"selected","turnId":"t","item":{"type":"agentMessage",
            "phase":"commentary","id":"m","text":text}}})
            .to_string(),
        );
        daemon.send(item.clone()).await.unwrap();
        // Drain the large UI frame so the relay can poll the archive child.
        assert_eq!(ui.next().await.unwrap().unwrap(), item);
        assert_eq!(entered.read_u8().await.unwrap(), b'x');
        let esc = Message::text(
            r#"{"id":2,"method":"turn/interrupt","params":{"threadId":"selected","turnId":"t"}}"#,
        );
        ui.send(esc.clone()).await.unwrap();
        assert_eq!(daemon.next().await.unwrap().unwrap(), esc);
        unblock.write_all(b"done\n").unwrap();
        assert_eq!(done.read_u8().await.unwrap(), b'y');
        assert!(
            root.path().join("released").exists(),
            "report timed out before Esc arrived"
        );
        let reports = std::fs::read_to_string(root.path().join("delivered")).unwrap();
        let mut received = String::new();
        for (i, line) in reports.lines().enumerate() {
            let batch: Value = serde_json::from_str(line).unwrap();
            assert_eq!(batch["index"], i);
            received.push_str(batch["delta"].as_str().unwrap());
        }
        assert_eq!(received, text);
        ui.close(None).await.unwrap();
        assert!(matches!(
            daemon.next().await.unwrap().unwrap(),
            Message::Close(_)
        ));
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(serve, scenario);
    })
    .await
    .unwrap();
}
