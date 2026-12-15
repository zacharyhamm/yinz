use super::*;
use crate::worker::protocol::tests::{capacity_overflow, legacy_frame};
use serde_json::json;
use std::{collections::TryReserveError, os::unix::ffi::OsStrExt};
use std::{io, os::fd::AsRawFd, time::Duration};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{io::Write, os::unix::process::CommandExt, process::Child, sync::Mutex};
use yinz_plugin_protocol::frame::FrameSize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Call,
    HostReply,
    HostFallback,
}

#[derive(Debug, PartialEq, Eq)]
enum StageFailure {
    Cap,
    Reserve,
    Serde,
}

#[derive(Debug)]
struct Staging {
    phase: Stage,
    reply_ok: Option<bool>,
    failure: Option<StageFailure>,
    failed_reservation: Option<usize>,
    io: PipeActivity,
    frame: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PipeActivity {
    writes: usize,
    bytes_written: usize,
    stdout_reads: usize,
    stdout_would_block: usize,
    pub(super) stderr_reads: usize,
    polls: usize,
}

struct PollObservation {
    descriptors: [(libc::c_int, libc::c_short); 3],
    timeout: libc::c_int,
    result: libc::c_int,
}

#[derive(Debug, PartialEq, Eq)]
enum Timing {
    Deadline { origin: Instant, deadline: Instant },
    StageEntered,
    ClockAdvanced(Instant),
    StageCompleted,
    Exchange(Instant),
    SendCheck(Instant),
}

struct CallClock {
    now: Instant,
    events: Vec<Timing>,
}

#[derive(Default)]
pub(super) struct Probe {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) watch: Option<adapter::Watch>,
    stages: Vec<Staging>,
    fault: Option<Stage>,
    exchanges: usize,
    capture_wire: bool,
    call_limit: Option<usize>,
    synthetic_len: Option<usize>,
    pub(super) source_len: Option<usize>,
    pub(super) short_write: bool,
    written: Vec<u8>,
    clock: Option<CallClock>,
    stop_after_receive_poll: bool,
    last_poll: Option<PollObservation>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    on_block: Option<Box<dyn FnOnce() + Send>>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) diagnostic: Option<diagnostics::Observation>,
    pub(super) io: PipeActivity,
    pub(super) call_sent: Option<PipeActivity>,
    pub(super) receive_size: Option<FrameSize>,
    pub(super) decodes: usize,
    pub(super) body_appends: usize,
}

impl Probe {
    pub(super) fn stage(&mut self, request: &Request) -> Result<Vec<u8>, FrameError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(w) = &self.watch {
            w.stage(request);
        }
        assert!(self.stages.len() < 3, "unexpected additional staged frame");
        let (phase, reply_ok) = match request {
            Request::Call(_) | Request::Next(_) | Request::Poll(_) => (Stage::Call, None),
            Request::HostReply(reply) => {
                let after_cap = self.stages.last().is_some_and(|stage| {
                    stage.phase == Stage::HostReply && stage.failure == Some(StageFailure::Cap)
                });
                let phase = if after_cap {
                    Stage::HostFallback
                } else {
                    Stage::HostReply
                };
                (phase, Some(reply.is_ok()))
            },
        };
        let mut failed_reservation = None;
        let mut first_growth = true;
        if let Some(clock) = &mut self.clock {
            clock.events.push(Timing::StageEntered);
        }
        let codec = if phase == Stage::Call {
            if let Some(len) = self.synthetic_len {
                STEEL_CODEC.checked_size(len)?;
            }
            yinz_plugin_protocol::frame::FrameCodec::new(self.call_limit.unwrap_or(PAYLOAD_CAP))
        } else {
            STEEL_CODEC
        };
        let result = codec.encode_json_with_reserve(request, |bytes, additional| {
            if !bytes.is_empty() && std::mem::take(&mut first_growth) {
                if self.fault == Some(phase) {
                    self.fault = None;
                    failed_reservation = Some(additional);
                    return Err(capacity_overflow());
                }
                if let Some(clock) = &mut self.clock {
                    clock.now += Duration::from_secs(7);
                    clock.events.push(Timing::ClockAdvanced(clock.now));
                }
            }
            bytes.try_reserve_exact(additional)
        });
        if let Some(clock) = &mut self.clock {
            assert!(result.is_ok());
            clock.events.push(Timing::StageCompleted);
        }
        let failure = match &result {
            Ok(_) => None,
            Err(FrameError::PayloadTooLarge { .. }) => Some(StageFailure::Cap),
            Err(FrameError::EncodeReserve(_)) => Some(StageFailure::Reserve),
            Err(FrameError::Serialize(_)) => Some(StageFailure::Serde),
            Err(error) => panic!("unexpected staging error: {error:?}"),
        };
        self.stages.push(Staging {
            phase,
            reply_ok,
            failure,
            failed_reservation,
            io: self.io,
            frame: result
                .as_ref()
                .ok()
                .filter(|_| self.capture_wire)
                .map(|frame| {
                    assert!(frame.len() <= 1024, "only capture small frames");
                    frame.clone()
                }),
        });
        result
    }

    pub(super) fn call_time(&self) -> Option<Instant> {
        self.clock.as_ref().map(|clock| clock.now)
    }

    pub(super) fn call_deadline(&mut self, origin: Instant, deadline: Instant) {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(w) = &mut self.watch {
            w.deadline(origin, deadline);
        }
        if let Some(clock) = &mut self.clock {
            clock.events.push(Timing::Deadline { origin, deadline });
        }
    }

    pub(super) fn exchange(&mut self, deadline: Instant) {
        self.exchanges += 1;
        if let Some(clock) = &mut self.clock {
            clock.events.push(Timing::Exchange(deadline));
        }
    }

    pub(super) fn send_check(&mut self, deadline: Instant) {
        if let Some(clock) = &mut self.clock
            && !clock
                .events
                .iter()
                .any(|event| matches!(event, Timing::SendCheck(_)))
        {
            clock.events.push(Timing::SendCheck(deadline));
        }
    }

    pub(super) fn write(&mut self, bytes: &[u8], result: &io::Result<usize>) {
        self.io.writes += 1;
        if let Ok(count) = *result {
            self.io.bytes_written += count;
            if self.capture_wire {
                assert!(
                    self.written.len() + count <= 2048,
                    "only capture small writes"
                );
                self.written.extend_from_slice(&bytes[..count]);
            }
        }
    }

    pub(super) fn read(&mut self, result: &io::Result<usize>) {
        self.io.stdout_reads += 1;
        if let Err(error) = result
            && error.kind() == io::ErrorKind::WouldBlock
        {
            self.io.stdout_would_block += 1;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if let Some(park) = self.on_block.take() {
                park();
            }
        }
    }

    pub(super) fn poll(
        &mut self,
        descriptors: &[libc::pollfd; 3],
        timeout: libc::c_int,
        result: libc::c_int,
    ) {
        self.io.polls += 1;
        self.last_poll = Some(PollObservation {
            descriptors: descriptors.map(|descriptor| (descriptor.fd, descriptor.events)),
            timeout,
            result,
        });
    }

    pub(super) fn after_receive_poll(&mut self) -> Result<()> {
        // An interrupted poll leaves the body pending. Observe the retry.
        if self.last_poll.as_ref().is_none_or(|poll| poll.result >= 0)
            && std::mem::take(&mut self.stop_after_receive_poll)
        {
            bail!("receive poll checkpoint");
        }
        Ok(())
    }
}

fn worker() -> WorkerRuntime {
    WorkerRuntime::new(&super::super::tests::binary(), |_, _, command| Ok(command)).unwrap()
}

fn history() -> WorkerRuntime {
    WorkerRuntime::historical(|_, _, command| Ok(command)).unwrap()
}

fn reaped(pid: u32) {
    for _ in 0..4 {
        // WNOWAIT leaves every wait status for the owned Child.
        let mut info = unsafe { std::mem::zeroed() };
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        assert_eq!(result, -1, "worker {pid} is still waitable");
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        assert_eq!(error.raw_os_error(), Some(libc::ECHILD), "{error}");
        return;
    }
    panic!("waitid repeatedly interrupted for worker {pid}");
}

fn assert_recovery(worker: &mut WorkerRuntime, pid: u32) {
    let answer = if worker.wire.is_some() {
        worker
            .acting(Entry::Enter(acting_client()))
            .eval("(+ 40 2)")
    } else {
        worker.eval("(+ 40 2)")
    };
    assert_eq!(answer.unwrap().result.unwrap(), ["42"]);
    assert_eq!(worker.process_id(), pid);
}

fn assert_unsent(worker: &mut WorkerRuntime, failure: StageFailure) -> Staging {
    let probe = worker.probe.take().unwrap();
    assert_eq!(probe.exchanges, 0);
    assert_eq!(probe.io, PipeActivity::default());
    let [stage]: [Staging; 1] = probe.stages.try_into().unwrap();
    assert_eq!(stage.phase, Stage::Call);
    assert_eq!(stage.failure, Some(failure));
    stage
}

fn assert_reserve_error(error: &anyhow::Error, stage: &Staging) {
    assert_eq!(error.to_string(), "serialize Steel worker frame");
    assert!(stage
        .failed_reservation
        .is_some_and(|size| (1..=1024).contains(&size)));
    let mut causes = error.chain().skip(1);
    assert!(matches!(
        causes
            .next()
            .and_then(|error| error.downcast_ref::<FrameError>()),
        Some(FrameError::EncodeReserve(_))
    ));
    assert!(causes.next().unwrap().is::<TryReserveError>());
    assert!(causes.next().is_none());
}

const PAYLOAD_CAP: usize = 100_663_296;
const EXACT_HEADER: [u8; 4] = [0x06, 0, 0, 0];
const FALLBACK: &str = "host reply exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB";
const CATCH_HOST_ERROR: &str = r#"(with-handler (lambda (error) (error-object-message error)) (yinz-command "GetYinzVersion"))"#;
const MODULE: &str = "(provide answer) (define answer 42)";
const RESOLVE: &str = r#"(yinz-plugin-resolve "./constant.scm")"#;

fn escaped_value(payload_len: usize, empty_envelope: &str) -> Value {
    let length = payload_len - empty_envelope.len();
    let mut text = "\0".repeat(length / 6);
    text.extend(std::iter::repeat_n('x', length % 6));
    Value::String(text)
}

fn oversized_host_reply(_: Option<Actor>, _: Option<String>, _: Value) -> Result<Value> {
    Ok(escaped_value(PAYLOAD_CAP + 1, r#"{"HostReply":{"Ok":""}}"#))
}

#[test]
fn worker_public_call_keeps_deadline_set_before_staging() {
    let mut worker = worker();
    let _root = initialize_parent(&mut worker);
    let pid = worker.process_id();
    let origin = Instant::now() - Duration::from_secs(1);
    let deadline = origin + Duration::from_secs(30);
    worker.probe = Some(Probe {
        clock: Some(CallClock {
            now: origin,
            events: Vec::new(),
        }),
        ..Probe::default()
    });
    assert_recovery(&mut worker, pid);
    let probe = worker.probe.take().unwrap();
    assert_eq!(probe.stages.len(), 1);
    assert_eq!(probe.stages[0].phase, Stage::Call);
    assert_eq!(probe.exchanges, 1);
    assert!(probe.io.bytes_written > 0);
    assert_eq!(
        probe.clock.unwrap().events,
        [
            Timing::Deadline { origin, deadline },
            Timing::StageEntered,
            Timing::ClockAdvanced(origin + Duration::from_secs(7)),
            Timing::StageCompleted,
            Timing::Exchange(deadline),
            Timing::SendCheck(deadline),
        ]
    );
}

#[test]
fn worker_call_cap_rejection_is_unsent_and_preserves_pid() {
    let mut worker = history();
    let pid = worker.process_id();
    let envelope = r#"{"Call":{"Load":""}}"#;
    for initial_render in [false, true] {
        let mut exact = |configuration| {
            let request = Request::Call(
                Load {
                    configuration,
                    initial_render,
                }
                .into(),
            );
            let frame = worker.stage(&request).unwrap();
            assert_eq!(frame.len(), 100_663_300);
            assert_eq!(frame[..HEADER_LEN], EXACT_HEADER);
            frame
        };
        let frame = exact(escaped_value(PAYLOAD_CAP, envelope));
        let prefix = if initial_render {
            br#"{"Call":{"Ldr1":"\u0000"#
        } else {
            br#"{"Call":{"Load":"\u0000"#
        };
        assert!(frame[HEADER_LEN..].starts_with(prefix));
        drop(frame);
        drop(exact(super::super::tests::limit_configuration("ABCD")));

        for configuration in [
            escaped_value(PAYLOAD_CAP + 1, envelope),
            super::super::tests::limit_configuration("ABCDE"),
        ] {
            worker.probe = Some(Probe::default());
            let error = worker.load(configuration, initial_render).unwrap_err();
            assert_eq!(
                format!("{error:#}"),
                "serialize Steel worker frame: Steel worker frame exceeds 96 MiB"
            );
            assert_unsent(&mut worker, StageFailure::Cap);
            assert_recovery(&mut worker, pid);
        }
    }
}

#[test]
fn worker_call_reserve_failure_is_unsent_and_preserves_pid() {
    let mut worker = history();
    let pid = worker.process_id();
    worker.probe = Some(Probe {
        fault: Some(Stage::Call),
        ..Probe::default()
    });
    let error = worker.eval("(+ 40 2)").unwrap_err();
    let stage = assert_unsent(&mut worker, StageFailure::Reserve);
    assert_reserve_error(&error, &stage);
    assert_recovery(&mut worker, pid);
}

#[test]
fn worker_call_reserve_failure_on_repl_poll_is_unsent() {
    let mut worker = history();
    let pid = worker.process_id();
    {
        let mut group = worker.group();
        let eval = group
            .eval(r#"(define answer 42) (display "kept") (yinz-log "diagnostic") answer"#)
            .unwrap();
        assert_eq!(eval.result.unwrap(), ["42"]);
        assert_eq!(eval.output, "kept");
        assert_eq!(eval.logs, "diagnostic\n");
        group.probe = Some(Probe {
            fault: Some(Stage::Call),
            ..Probe::default()
        });
        let error = group.repl_poll().unwrap_err();
        let stage = assert_unsent(&mut group, StageFailure::Reserve);
        assert_reserve_error(&error, &stage);
        assert!(!group.failed());
    }
    let mut group = worker.group();
    let eval = group.eval("answer").unwrap();
    assert_eq!(eval.result.unwrap(), ["42"]);
    assert!(eval.output.is_empty() && eval.logs.is_empty());
    let poll = group.repl_poll().unwrap();
    poll.result.unwrap();
    assert!(poll.output.is_empty() && poll.logs.is_empty());
    assert_eq!(group.process_id(), pid);
}

#[test]
fn worker_call_serialize_error_is_unsent_and_preserves_pid() {
    let mut worker = history();
    let pid = worker.process_id();
    worker.probe = Some(Probe::default());
    let path = Path::new(std::ffi::OsStr::from_bytes(b"\xff.scm"));
    let error = worker.eval_with_path("(+ 40 2)", Some(path)).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "serialize Steel worker frame: path contains invalid UTF-8 characters"
    );
    let mut causes = error.chain().skip(1);
    assert!(causes.next().unwrap().is::<serde_json::Error>());
    assert!(causes.next().is_none());
    assert_unsent(&mut worker, StageFailure::Serde);
    assert_recovery(&mut worker, pid);
}

#[test]
fn worker_host_reply_cap_rejection_sends_only_small_fallback() {
    let mut worker = WorkerRuntime::historical(oversized_host_reply).unwrap();
    let pid = worker.process_id();
    worker.probe = Some(Probe {
        capture_wire: true,
        ..Probe::default()
    });
    let result = worker.eval(CATCH_HOST_ERROR).unwrap();
    assert_eq!(result.result.unwrap(), [format!("\"{FALLBACK}\"")]);
    let probe = worker.probe.take().unwrap();
    let [call, primary, fallback]: [Staging; 3] = probe.stages.try_into().unwrap();
    assert_eq!(call.phase, Stage::Call);
    assert_eq!(primary.phase, Stage::HostReply);
    assert_eq!(primary.reply_ok, Some(true));
    assert_eq!(primary.failure, Some(StageFailure::Cap));
    assert_eq!(fallback.phase, Stage::HostFallback);
    assert_eq!(fallback.reply_ok, Some(false));
    assert_eq!(primary.io.writes, fallback.io.writes);
    assert_eq!(primary.io.bytes_written, fallback.io.bytes_written);
    let expected = legacy_frame(&format!(r#"{{"HostReply":{{"Err":"{FALLBACK}"}}}}"#));
    assert_eq!(fallback.frame.unwrap(), expected);
    assert_eq!(
        probe.written[..primary.io.bytes_written],
        call.frame.unwrap()
    );
    assert_eq!(probe.written[primary.io.bytes_written..], expected);
    assert_recovery(&mut worker, pid);
}

fn assert_reply_failure(worker: &mut WorkerRuntime, source: &str, phase: Stage) {
    let pid = worker.process_id();
    let interrupt = worker.interruption_handle();
    worker.probe = Some(Probe {
        fault: Some(phase),
        capture_wire: true,
        ..Probe::default()
    });
    let result = worker.eval(source);
    reaped(pid);
    let error = result.unwrap_err();
    let probe = worker.probe.take().unwrap();
    assert_eq!(probe.exchanges, 1);
    let call_sent = probe.call_sent.expect("the triggering Call was sent");
    assert!(call_sent.writes > 0);
    assert_eq!(probe.io.writes, call_sent.writes, "reply write attempts");
    assert_eq!(
        probe.io.bytes_written, call_sent.bytes_written,
        "reply bytes written"
    );
    let mut stages = probe.stages.into_iter();
    let call = stages.next().unwrap();
    assert_eq!(call.phase, Stage::Call);
    assert_eq!(call.failure, None);
    assert_eq!(probe.written, call.frame.unwrap());
    let primary = stages.next().unwrap();
    assert_eq!(primary.reply_ok, Some(true));
    let failed = if phase == Stage::HostFallback {
        assert_eq!(primary.phase, Stage::HostReply);
        assert_eq!(primary.failure, Some(StageFailure::Cap));
        assert_eq!(primary.failed_reservation, None);
        let fallback = stages.next().unwrap();
        assert_eq!(fallback.reply_ok, Some(false));
        fallback
    } else {
        primary
    };
    assert_eq!(failed.phase, phase);
    assert_eq!(failed.failure, Some(StageFailure::Reserve));
    assert_reserve_error(&error, &failed);
    assert!(stages.next().is_none());
    drop(interrupt);
}

#[test]
fn worker_host_reply_reserve_failure_retires_owned_child() {
    assert_reply_failure(&mut history(), CATCH_HOST_ERROR, Stage::HostReply);
}

#[test]
fn worker_host_reply_fallback_reserve_failure_retires_owned_child() {
    let mut worker = WorkerRuntime::historical(oversized_host_reply).unwrap();
    assert_reply_failure(&mut worker, CATCH_HOST_ERROR, Stage::HostFallback);
}

fn eval_with_observed_wire(
    worker: &mut WorkerRuntime,
    source: &str,
    reply: (Stage, &str),
) -> Result<Vec<String>> {
    worker.probe = Some(Probe {
        capture_wire: true,
        ..Probe::default()
    });
    let result = worker.eval(source);
    let probe = worker.probe.take().unwrap();
    assert_eq!(probe.exchanges, 1);
    let [call, staged_reply]: [Staging; 2] = probe.stages.try_into().unwrap();
    assert_eq!((call.phase, staged_reply.phase), (Stage::Call, reply.0));
    let expected_call = legacy_frame(&format!(
        r#"{{"Call":{{"Eval":{{"source":{},"path":null,"root":null}}}}}}"#,
        json!(source)
    ));
    let expected_reply = legacy_frame(reply.1);
    assert_eq!(call.frame.unwrap(), expected_call);
    assert_eq!(staged_reply.frame.unwrap(), expected_reply);
    assert_eq!(staged_reply.io.bytes_written, expected_call.len());
    assert!(staged_reply.io.writes > 0);
    assert!(probe.io.writes > staged_reply.io.writes);
    assert_eq!(probe.written, [expected_call, expected_reply].concat());
    result?.result
}

#[test]
fn worker_reads_modules_after_confinement_without_callbacks() {
    use super::super::tests::file_params;
    let mut worker =
        WorkerRuntime::historical(|_, _, command| panic!("unexpected host call: {command}"))
            .unwrap();
    let pid = worker.process_id();
    // Ready follows confine_process. No inherited descriptor can name these files.
    let directory = tempfile::tempdir().unwrap();
    let dir = directory.path().canonicalize().unwrap();
    let entry = dir.join("main.scm");
    std::fs::create_dir(dir.join("nested")).unwrap();
    std::fs::write(dir.join("constant.scm"), MODULE).unwrap();
    std::fs::write(
        dir.join("nested/value.ss"),
        r#"(require "../constant.scm") (provide result) (define result (+ answer 1))"#,
    )
    .unwrap();

    let mut observed = |source: &str, install: bool| {
        worker.probe = Some(Probe {
            capture_wire: true,
            ..Probe::default()
        });
        let (result, root) = if install {
            (
                Ok(worker
                    .eval_with_source_root(source, None, file_params(entry.clone()))
                    .unwrap()
                    .result
                    .unwrap()),
                json!({"entry": entry, "repository_root": null, "location": {"File": entry}}),
            )
        } else {
            (worker.eval(source).unwrap().result, Value::Null)
        };
        let probe = worker.probe.take().unwrap();
        assert_eq!(probe.exchanges, 1);
        let [call]: [Staging; 1] = probe.stages.try_into().unwrap();
        assert_eq!(call.phase, Stage::Call);
        assert_eq!(probe.written, call.frame.unwrap());
        let expected = json!({"Call":{"Eval":{"source":source,"path":null,"root":root}}});
        assert_eq!(
            STEEL_CODEC
                .read_json::<Value>(&mut probe.written.as_slice())
                .unwrap(),
            expected
        );
        result
    };
    let imported = observed(r#"(require "./nested/value.ss") result"#, true).unwrap();
    assert_eq!(imported.last().unwrap(), "43");
    for (source, path) in [
        ("(yinz-plugin-location)", entry.clone()),
        (RESOLVE, dir.join("constant.scm")),
    ] {
        let location = url::Url::from_file_path(path).unwrap();
        assert_eq!(
            observed(source, false).unwrap(),
            [json!(location.as_str()).to_string()]
        );
    }
    for source in [
        r#"(require "../escape.scm")"#,
        r#"(yinz-plugin-resolve "../escape.scm")"#,
    ] {
        let error = observed(source, false).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("module path escapes source root"),
            "{error:#}"
        );
    }

    worker.host = Box::new(|_, _, command| {
        if command == "allow" {
            Ok(json!(42))
        } else {
            bail!("permission denied");
        }
    });
    let host_ok = (Stage::HostReply, r#"{"HostReply":{"Ok":42}}"#);
    let host_err = (
        Stage::HostReply,
        r#"{"HostReply":{"Err":"permission denied"}}"#,
    );
    assert_eq!(
        eval_with_observed_wire(&mut worker, r#"(yinz-command "allow")"#, host_ok).unwrap(),
        ["42"]
    );
    let error =
        eval_with_observed_wire(&mut worker, r#"(yinz-command "deny")"#, host_err).unwrap_err();
    assert!(error.to_string().contains("permission denied"), "{error:#}");

    assert_recovery(&mut worker, pid);
}

fn assert_header_only(worker: &WorkerRuntime, header: [u8; HEADER_LEN], capacity: usize) {
    assert_eq!(*worker.transport.pending(), header);
    assert_eq!(worker.transport.pending().capacity(), capacity);
    assert!(capacity <= 8192);
    // The attached reader stores the body separately from the pending header.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert_eq!(worker.transport.0.body_capacity(), 0);
}

#[test]
fn worker_rejects_buffered_cap_plus_one_header_before_body_work() {
    let mut worker = history();
    let pid = worker.process_id();
    let interrupt = worker.interruption_handle();
    let header = [0x06, 0, 0, 1];
    assert!(worker.transport.pending().is_empty());
    worker.transport.seed(&header);
    let capacity = worker.transport.pending().capacity();
    worker.probe = Some(Probe::default());
    let result = worker.receive(Instant::now() + DEADLINE);
    reaped(pid);
    let error = result.err().expect("cap plus one must be rejected");
    assert_eq!(format!("{error:#}"), "Steel worker frame exceeds 96 MiB");
    let probe = worker.probe.take().unwrap();
    assert_eq!(probe.io, PipeActivity::default());
    assert_eq!(probe.receive_size, None);
    assert_eq!(probe.decodes, 0);
    assert_eq!(probe.body_appends, 0);
    assert_header_only(&worker, header, capacity);
    drop(interrupt);
}

#[test]
fn worker_admits_exact_cap_header_and_polls_for_body() {
    let mut worker = history();
    let pid = worker.process_id();
    assert!(worker.transport.pending().is_empty());
    worker.transport.seed(&EXACT_HEADER);
    let capacity = worker.transport.pending().capacity();
    worker.probe = Some(Probe {
        stop_after_receive_poll: true,
        ..Probe::default()
    });
    let deadline = Instant::now() + DEADLINE;
    let error = worker
        .receive(deadline)
        .err()
        .expect("expected poll checkpoint");
    assert_eq!(error.to_string(), "receive poll checkpoint");
    assert!(Instant::now() < deadline);
    let probe = worker.probe.take().unwrap();
    let size = probe.receive_size.unwrap();
    assert_eq!(size.payload_len(), PAYLOAD_CAP);
    assert_eq!(size.frame_len(), 100_663_300);
    assert!(probe.io.polls > 0);
    assert_eq!(probe.io.stdout_would_block, probe.io.polls);
    let poll = probe.last_poll.expect("expected a native poll");
    let enabled_descriptors: Vec<_> = poll
        .descriptors
        .into_iter()
        .filter(|(fd, _)| *fd >= 0)
        .collect();
    assert_eq!(
        enabled_descriptors,
        [
            (worker.transport.pipes().1.as_raw_fd(), libc::POLLIN),
            (worker.transport.pipes().2.as_raw_fd(), libc::POLLIN),
        ],
        "pending body poll should only watch the worker's output pipes"
    );
    assert!(poll.timeout > 0, "pending body poll must allow a wait");
    assert_eq!(poll.result, 0, "worker pipes should still be pending");
    assert_eq!(probe.decodes, 0);
    assert_eq!(probe.body_appends, 0);
    assert_header_only(&worker, EXACT_HEADER, capacity);
    worker.transport.seed(&[]);
    assert_recovery(&mut worker, pid);
}

#[test]
fn worker_malformed_response_consumes_one_buffered_frame() {
    let mut worker = history();
    let pid = worker.process_id();
    assert!(worker.transport.pending().is_empty());
    let following = legacy_frame(
        r#"{"Finished":{"result":{"Ok":{"Rld0":"following"}},"output":"","logs":""}}"#,
    );
    worker
        .transport
        .seed(&[legacy_frame("{"), following.clone()].concat());
    worker.probe = Some(Probe::default());
    let deadline = Instant::now() + DEADLINE;
    let error = worker
        .receive(deadline)
        .err()
        .expect("malformed response must fail");
    assert_eq!(error.to_string(), "decode Steel worker response");
    let mut causes = error.chain().skip(1);
    let cause = causes
        .next()
        .unwrap()
        .downcast_ref::<serde_json::Error>()
        .unwrap();
    assert_eq!(cause.classify(), serde_json::error::Category::Eof);
    assert_eq!((cause.line(), cause.column()), (1, 1));
    assert!(causes.next().is_none());
    assert_eq!(*worker.transport.pending(), following);
    assert!(matches!(
        worker.receive(deadline).unwrap(),
        Response::Finished(Finished { result:Arm::Ok(Output::RenderBeforeLoad(text)), .. }) if text == "following"
    ));
    assert!(worker.transport.pending().is_empty());
    let probe = worker.probe.take().unwrap();
    assert_eq!(probe.decodes, 2);
    assert_eq!(probe.body_appends, 0);
    assert_eq!(probe.io, PipeActivity::default());
    assert_recovery(&mut worker, pid);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "worker_transport/diagnostics.rs"]
mod diagnostics;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "worker_transport/native_bootstrap.rs"]
mod native_bootstrap;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "worker_transport/native_fixture.rs"]
mod native_fixture;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "worker_transport/native_scope.rs"]
pub(super) mod native_scope;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "worker_transport/native_startup.rs"]
pub(super) mod native_startup;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "worker_transport/native_wait.rs"]
pub(super) mod native_wait;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn worker_startup_rejects_invalid_custody_evidence() {
    native_bootstrap::controls();
    native_wait::controls();
    native_startup::controls();
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn round_trip(runtime: &mut WorkerRuntime, scope: &native_scope::Scope) {
    let pid = runtime.process_id();
    let text = "界".repeat(3 * 1024 * 1024);
    // The shipping image exposes the admitted Pane payload before bool conversion.
    // The historical controlled peer retains the original Invoke assertion.
    let echo = if runtime.wire.is_some() {
        runtime.description::<Value>(
            Operation::Describe {
                configuration: json!({"text":text}),
            },
            "reading echo",
        )
    } else {
        runtime.invoke("echo", vec![json!(text)])
    };
    assert_eq!(echo.unwrap().result.unwrap(), text);
    scope.mark("echo", 35);
    runtime.host = Box::new({
        let scope = scope.clone();
        move |_, _, value| {
            assert_eq!(value, json!("large reply"));
            scope.mark("callback", 35);
            Ok(json!(text))
        }
    });
    let source = r#"(utf8-length (yinz-command "large reply"))"#;
    let reply = if runtime.wire.is_some() {
        runtime.acting(Entry::Enter(acting_client())).eval(source)
    } else {
        runtime.eval(source)
    };
    assert_eq!(reply.unwrap().result.unwrap(), ["9437184"]);
    scope.mark("bytes9437184", 35);
    assert_recovery(runtime, pid);
    assert!(runtime.process.status().unwrap().is_none());
    scope.mark("reuse", 35);
}

macro_rules! native_case {
    ($name:ident,$case:ident $(($kind:ident))?) => {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        #[test]
        fn $name() {
            use native_scope::{enter, Case, Inputs};
            let name = concat!("worker::client::tests::", stringify!($name));
            let input = Inputs::capture();
            enter(&input, Case::$case $((native_startup::Kind::$kind))?, name, None)
                .unwrap_or_else(|error| panic!("{}", error.explain(&input)));
        }
    };
}
native_case!(
    worker_send_deadline_kills_a_child_with_a_full_input_pipe,
    Deadline
);
native_case!(
    worker_send_cancellation_releases_a_full_input_pipe,
    Interrupt
);
native_case!(
    worker_transports_large_requests_and_host_replies_after_forced_backpressure,
    Large
);
native_case!(worker_control_eof_exits_during_pending_host_reply, Eof);
native_case!(worker_early_setup_unwind_reaps_owned_child, Unwind);
native_case!(worker_rescues_blocked_native_wait, Rescue);
native_case!(
    worker_native_guard_rejects_unverified_or_terminal_child,
    Wrong
);
native_case!(worker_confined_large_invoke_and_host_reply_round_trip, Main);
native_case!(worker_startup_pending, Startup(Pending));
native_case!(worker_startup_revoked, Startup(Revoked));
native_case!(worker_startup_exec_revoked, Startup(ExecRevoked));
native_case!(worker_startup_promotion_queued, Startup(PromotionQueued));
native_case!(worker_startup_exec_queued, Startup(ExecQueued));
native_case!(worker_startup_refused, Startup(Refused));
native_case!(worker_startup_short_publication, Startup(ShortPublication));
native_case!(worker_startup_short_ack, Startup(ShortAck));
native_case!(
    worker_startup_short_promotion_grant,
    Startup(ShortPromotionGrant)
);
native_case!(worker_startup_short_exec_grant, Startup(ShortExecGrant));
native_case!(worker_startup_exec_enoent, Startup(ExecEnoent));
native_case!(worker_startup_witness_closed, Startup(WitnessClosed));
native_case!(worker_startup_before_ready, Startup(BeforeReady));
native_case!(worker_startup_unpublished, Startup(Unpublished));
native_case!(worker_startup_report_stop, Startup(ReportStop));
native_case!(worker_startup_report_unwind, Startup(ReportUnwind));
native_case!(worker_startup_late_child, Startup(LateChild));

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn worker_native_entry_rejects_unqualified_runs_before_launch() {
    use native_scope::{enter, Case, Inputs, Refusal};
    let name = "worker::client::tests::worker_send_deadline_kills_a_child_with_a_full_input_pipe";
    let mut good = Inputs::capture();
    // The entry test itself is outside the group. Project its real run receipt
    // onto the deadline selection without modifying the process environment.
    // Direct Cargo has no runner receipt. Exercise the same ordering with
    // local inputs only in that harness. No fixture can pass the stop point.
    let bare;
    if !good.vars.keys().any(|k| {
        k.starts_with("NEXTEST")
            || k.starts_with("YINZ_STEEL_")
            || k == "YINZ_TEST_WORKER_GENERATION"
    }) {
        bare = tempfile::tempdir().unwrap();
        let root = bare.path();
        let snapshot = root.join("unit.toml");
        std::fs::write(&snapshot, include_bytes!("../../../.config/nextest.toml")).unwrap();
        let mut permissions = snapshot.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&snapshot, permissions).unwrap();
        std::fs::create_dir(root.join("worker")).unwrap();
        let worker = root.join("worker/yinz");
        std::fs::File::create_new(&worker).unwrap();
        for (key, value) in [
            ("NEXTEST_RUN_ID", "12345678-1234-1234-1234-123456789abc"),
            ("NEXTEST", "1"),
            ("NEXTEST_ATTEMPT", "1"),
            ("NEXTEST_TOTAL_ATTEMPTS", "1"),
            ("NEXTEST_PROFILE", "unit"),
            ("NEXTEST_EXECUTION_MODE", "process-per-test"),
            ("NEXTEST_TEST_THREADS", "1"),
            ("NEXTEST_RUN_MODE", "test"),
            ("NEXTEST_TEST_PHASE", "run"),
            ("NEXTEST_BINARY_ID", "yinz-steel"),
            ("NEXTEST_VERSION", "0.9.148"),
            (
                "NEXTEST_WORKSPACE_ROOT",
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .parent()
                    .unwrap()
                    .to_str()
                    .unwrap(),
            ),
            ("YINZ_STEEL_UNIT", "qualified"),
            ("YINZ_STEEL_CONFIG", snapshot.to_str().unwrap()),
            ("YINZ_TEST_CACHE_ROOT", root.to_str().unwrap()),
            ("YINZ_COMPILATION_WORKER", worker.to_str().unwrap()),
            ("YINZ_TEST_WORKER_GENERATION", worker.to_str().unwrap()),
        ] {
            good.vars.insert(key.into(), value.into());
        }
    }
    good.args = vec!["--exact".into(), name.into(), "--nocapture".into()];
    good.vars
        .insert("NEXTEST_TEST_GROUP".into(), "steel-native".into());
    good.vars
        .insert("NEXTEST_TEST_GROUP_SLOT".into(), "0".into());
    good.vars.insert("NEXTEST_TEST_NAME".into(), name.into());
    if let Some(run) = good.vars.get("NEXTEST_RUN_ID") {
        good.vars.insert(
            "NEXTEST_ATTEMPT_ID".into(),
            format!("{run}:yinz-steel${name}"),
        );
    }
    // Check the positive control before attributing a refusal to a mutation.
    let mut control = 0;
    enter(&good, Case::Deadline, name, Some(&mut control))
        .unwrap_or_else(|error| panic!("Entry test prerequisite failed. {}", error.explain(&good)));
    assert_eq!(control, 1);

    native_startup::entry_controls(&good);
    let mut boundaries = 0;
    let mut test = |input: &Inputs| enter(input, Case::Deadline, name, Some(&mut boundaries));
    for (key, value, expected) in [
        ("YINZ_STEEL_UNIT", None, Refusal::Receipt),
        ("NEXTEST_RUN_ID", None, Refusal::Runner),
        ("NEXTEST", None, Refusal::Runner),
        ("YINZ_STEEL_CONFIG", Some("absent"), Refusal::Config),
        ("NEXTEST_TEST_NAME", Some("other"), Refusal::Runner),
        ("NEXTEST_PROFILE", Some("default"), Refusal::Runner),
        ("NEXTEST_TEST_PHASE", Some("list"), Refusal::Runner),
        ("NEXTEST_BINARY_ID", Some("other"), Refusal::Runner),
        ("NEXTEST_TEST_GROUP", Some("@global"), Refusal::Runner),
        ("NEXTEST_EXECUTION_MODE", Some("shared"), Refusal::Runner),
    ] {
        let mut input = good.clone();
        input.vars.remove(key);
        if let Some(v) = value {
            input.vars.insert(key.into(), v.into());
        }
        assert_eq!(test(&input), Err(expected), "{key}");
    }
    let mut image = good.clone();
    image.image[0] ^= 1;
    assert_eq!(test(&image), Err(Refusal::Image));
    let mut shared = good.clone();
    shared.args.clear();
    assert_eq!(test(&shared), Err(Refusal::Runner));
    let mut fallback = good.clone();
    fallback.vars.retain(|k, _| !k.starts_with("NEXTEST"));
    assert_eq!(test(&fallback), Err(Refusal::Runner));
    fallback.vars.remove("YINZ_STEEL_CONFIG");
    fallback
        .vars
        .insert("YINZ_STEEL_UNIT".into(), "fallback".into());
    fallback.args.clear();
    assert_eq!(test(&fallback), Err(Refusal::Receipt));
    assert!(Refusal::Receipt
        .explain(&fallback)
        .contains("Cargo fallback"));
    let mut refused = good;
    refused.vars.remove("YINZ_STEEL_CONFIG");
    refused
        .vars
        .insert("YINZ_STEEL_UNIT".into(), "unqualified".into());
    refused
        .vars
        .insert("YINZ_STEEL_REFUSAL".into(), "unset NEXTEST_RETRIES".into());
    let error = test(&refused).unwrap_err();
    assert_eq!(error, Refusal::Receipt);
    assert!(error.explain(&refused).contains("unset NEXTEST_RETRIES"));
    assert_eq!(boundaries, 0);
}

// The full-size callers already reserve the entire unit pool. Feed the
// decoded pair directly to the client, independent of the server's encoder.
pub(in crate::worker) fn reject_render_pair(render: Output, logs: String) {
    let mut charges = Charges::default();
    let mut terminal = Finished::empty(Arm::Prefixed);
    terminal.logs = Logs::Plain(logs);
    let error = charges
        .finish(ResultKind::Render, Some(Arm::Ok(render)), terminal, false)
        .unwrap_err();
    assert_eq!(error.to_string(), "invalid Steel result framing");
    assert!(!charges.completed);
}

#[test]
fn worker_unix_transport_surface() {
    use crate::worker::WorkerRuntime as Runtime;
    use unix::{Process as UnixProcess, Transport};
    let _: fn(Command) -> Result<(Arc<UnixProcess>, Transport)> = Transport::spawn;
    let _: fn(&mut Transport, &mut Session<'_, UnixProcess>, &[u8], Instant) -> Result<()> =
        Transport::send;
    type SendActing =
        fn(&mut Transport, &mut Session<'_, UnixProcess>, &[u8; 25], &[u8], Instant) -> Result<()>;
    let _: SendActing = Transport::send_acting;
    let _: fn(&mut Transport, &mut Session<'_, UnixProcess>, &[u8], Instant) -> Result<()> =
        Transport::send_forbidden_reply;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    adapter::unix_partial_write();
    let _: fn(&mut Transport, &mut Session<'_, UnixProcess>, Instant) -> Result<Vec<u8>> =
        Transport::receive;
    let _: fn(&UnixProcess) -> Result<Option<std::process::ExitStatus>> = UnixProcess::status;
    let _: fn(&UnixProcess) = UnixProcess::terminate;
    let _: fn(&UnixProcess) -> u32 = UnixProcess::pid;
    type HostCallback = fn(Option<Actor>, Option<String>, Value) -> Result<Value>;
    let _: fn(&Path, HostCallback) -> Result<Runtime> = Runtime::new;
    type StderrCallback = fn(&[u8]) -> std::io::Result<()>;
    let _: fn(&Path, HostCallback, StderrCallback) -> Result<Runtime> = Runtime::new_with_stderr;
    let _: fn(&mut Transport) -> &mut ChildStderr = Transport::stderr;
    let _: fn(&Runtime) -> InterruptHandle = Runtime::interruption_handle;
    let _: fn(&mut Runtime, &str) -> Result<Outcome<Vec<String>>> = Runtime::eval;
    type EvalWithPath = fn(&mut Runtime, &str, Option<&Path>) -> Result<Outcome<Vec<String>>>;
    let _: EvalWithPath = Runtime::eval_with_path;
    let _: fn(&mut Runtime, &str) -> Result<Outcome<Value>> = Runtime::value;
    let _: fn(&mut Runtime, &str, Vec<Value>) -> Result<Outcome<Value>> = Runtime::invoke;
    type RootEval = fn(
        &mut Runtime,
        &str,
        Option<&Path>,
        SourceParams,
    ) -> Result<Outcome<Vec<String>, EvalError>>;
    let _: RootEval = Runtime::eval_with_source_root;
    let _: fn(&mut Runtime, crate::ServerMetadata) -> Result<Outcome<()>> =
        Runtime::set_server_metadata;
    type Lifecycle = Result<Outcome<LifecycleResult>>;
    let _: fn(&mut Runtime, Value, bool) -> Lifecycle = Runtime::load;
    type EventCall = fn(&mut Runtime, Value) -> Lifecycle;
    let _: [EventCall; 4] = [
        Runtime::update,
        Runtime::pipe,
        Runtime::web,
        Runtime::palette,
    ];
    let _: fn(&mut Runtime, usize, usize) -> Lifecycle = Runtime::render;
    let _: [fn(&mut Runtime) -> Lifecycle; 4] = [
        Runtime::unload,
        Runtime::unload_status,
        Runtime::cancel,
        Runtime::tick,
    ];
    let _: fn(&mut Runtime, Actor) -> Lifecycle = Runtime::retire_client;
    let _: fn(&mut Runtime, String, Result<PermissionStatus, String>) -> Lifecycle =
        Runtime::permission_result;
    let _: fn(Arc<crate::worker::Process>) -> InterruptTarget = InterruptTarget::Process;
    let _: fn(&crate::worker::Process) = Process::terminate;
    let _: fn(&InterruptHandle) = InterruptHandle::interrupt;
    let _: fn(&InterruptHandle) = InterruptHandle::resume;
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "worker_transport/adapter.rs"]
pub(super) mod adapter;

#[test]
fn typed_worker_ops_request_boundaries() {
    let _: fn(&mut WorkerRuntime, String) -> Result<Outcome<LifecycleResult>> =
        WorkerRuntime::bind_worker;
    let _: fn(&mut WorkerRuntime, String, String) -> Result<Outcome<LifecycleResult>> =
        WorkerRuntime::worker_message;
    let _: fn(&mut WorkerRuntime, Value) -> Result<Outcome<LifecycleResult>> =
        WorkerRuntime::worker_event;
    let mut worker = history();
    let pid = worker.process_id();
    worker
        .eval(
            r#"
        (define received 0)
        (define (receive . args) (set! received (+ received 1)) (void))
        (set! yinz-worker-bind receive)
        (set! yinz-worker-message receive)
        (set! yinz-worker-event receive)"#,
        )
        .unwrap()
        .result
        .unwrap();
    for (index, overhead) in [43 + 2, 47 + 2 + 2, 44 + 2].into_iter().enumerate() {
        for extra in [1, 0] {
            let Value::String(text) = escaped_value(PAYLOAD_CAP + extra, &" ".repeat(overhead))
            else {
                unreachable!()
            };
            if extra == 1 {
                worker.probe = Some(Probe::default());
            }
            let result = match index {
                0 => worker.bind_worker(text),
                1 => worker.worker_message(String::new(), text),
                _ => worker.worker_event(text.into()),
            };
            if extra == 1 {
                assert_eq!(
                    format!("{:#}", result.unwrap_err()),
                    "serialize Steel worker frame: Steel worker frame exceeds 96 MiB"
                );
                assert_unsent(&mut worker, StageFailure::Cap);
            } else {
                assert_eq!(result.unwrap().result.unwrap(), LifecycleResult::default());
            }
            assert_eq!(
                worker.value("received").unwrap().result.unwrap(),
                index + 1 - extra
            );
            assert_recovery(&mut worker, pid);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn scoped_hostcall_preserves_encoded_admission() {
    use native_fixture::{channels, Pin, Witness, READ};
    let actor = Actor {
        id: 2,
        generation: Some("e28a2613-873e-4ec0-97c9-03904a897cf0".into()),
    };
    let menu = |context| json!({"SetContextMenu":{"request_id":13,"items":[{"context":{"label":context}}]}});
    let exact = menu("a");
    let limit = 85 + 1 + 38 + 4 + exact.to_string().len();
    assert_eq!(menu("ab").to_string().len(), exact.to_string().len() + 1);
    for command in [exact.clone(), menu("ab")] {
        let scope = crate::bridge::Scope::Scoped {
            actor: Some(actor.clone()),
            permission_id: None,
        };
        let converted = scope.command(&crate::to_scheme(&command).unwrap()).unwrap();
        crate::binary::decode_command(converted.clone()).unwrap();
        assert_eq!(converted, command);
        let response = Response::HostCall {
            actor: Some(actor.clone()),
            permission_id: None,
            command,
        };
        assert!(STEEL_CODEC.encode_json(&response).unwrap().len() - 4 <= limit);
    }
    let pin = Pin::open();
    let until = native_scope::now() + 30_000_000_000;
    let (control, launch) = channels(pin.image, until, false, None).unwrap();
    let (mut worker, ack, identity) = launch.launch(None, Some(limit));
    control.challenge(until);
    let actual = Witness::receive(&ack, until);
    let guard = worker.process.1.clone().unwrap();
    assert!(worker
        .process
        .0
        .inspect(|child| guard.enroll(child, actual == identity && pin.current())));
    control.send(READ, until);
    let pid = worker.process_id();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let sent = calls.clone();
    worker.host = Box::new(move |actor, id, command| {
        sent.lock().unwrap().push((actor, id, command));
        Ok(Value::Null)
    });
    worker
        .invoke("yinz-async-enter", vec![actor.clone().into_sdk()])
        .unwrap()
        .result
        .unwrap();
    worker.eval(r#"(define count 0)
        (define (send text)
          (set! count (+ count 1))
          (display "out") (yinz-log "log")
          (json-null? (yinz-command (hash "SetContextMenu" (hash "request_id" 13 "items" (list (hash "context" (hash "label" text))))))))"#).unwrap().result.unwrap();
    for (context, total) in [("a", 1), ("ab", 1), ("", 2)] {
        worker.frames = Some(vec![]);
        worker.probe = Some(Probe {
            capture_wire: true,
            ..Default::default()
        });
        let outcome = worker.eval(&format!("(send {context:?})")).unwrap();
        assert_eq!(outcome.output, "out");
        assert_eq!(outcome.logs, "log\n");
        let probe = worker.probe.take().unwrap();
        let frames = worker.frames.take().unwrap();
        let tags: Vec<_> = frames.iter().map(|f| f.0).collect();
        if context == "ab" {
            let error = format!("{:#}", outcome.result.unwrap_err());
            assert!(error.contains("serialize Steel worker frame"), "{error}");
            assert!(!error.contains("Steel worker frame exceeds 96 MiB"));
            assert_eq!(tags, ["call", "finished"]);
            assert_eq!(probe.stages.len(), 1);
            assert_eq!(
                probe.written,
                probe.stages[0].frame.as_ref().unwrap().as_slice()
            );
        } else {
            assert_eq!(outcome.result.unwrap(), ["#true"]);
            assert_eq!(tags, ["call", "callback", "finished"]);
            assert_eq!(probe.stages.len(), 2);
            assert_eq!(probe.stages[1].phase, Stage::HostReply);
            assert_eq!(probe.stages[1].reply_ok, Some(true));
            assert_eq!(
                calls.lock().unwrap()[total - 1],
                (Some(actor.clone()), None, menu(context))
            );
        }
        assert_eq!(calls.lock().unwrap().len(), total);
        assert_eq!(worker.process_id(), pid);
    }
    assert_eq!(worker.value("count").unwrap().result.unwrap(), 3);
    worker.tick().unwrap().result.unwrap();
    assert_eq!(worker.process_id(), pid);
    worker.process.terminate();
    guard.verify(Cause::Terminate, None);
}

#[test]
fn describe_configuration_fit_and_unsent_over() {
    for typed in [false, true] {
        let mut w = history();
        let pid = w.process_id();
        w.eval(
            r#"(define calls 0)
          (set! yinz-pane-declared? (lambda (cfg)
            (set! calls (+ calls 1))
            (equal? (hash-ref cfg "x") (make-string 16777207 (integer->char 27)))))"#,
        )
        .unwrap()
        .result
        .unwrap();
        for extra in ["", "x"] {
            let cfg = json!({"x":"\x1b".repeat(16_777_207)+extra});
            assert_eq!(
                46 + protocol::tests::encoded_size(&cfg),
                PAYLOAD_CAP + extra.len()
            );
            w.frames = Some(vec![]);
            w.probe = Some(Probe::default());
            let result = if typed {
                w.describe(cfg)
            } else {
                w.invoke("yinz-pane-declared?", vec![cfg])
                    .map(|out| out.map(|v| v.as_bool().unwrap()))
            };
            if extra.is_empty() {
                assert!(result.unwrap().result.unwrap());
                assert_eq!(w.frames.as_ref().unwrap()[0], ("call", PAYLOAD_CAP));
                w.probe = None;
            } else {
                assert_eq!(
                    format!("{:#}", result.unwrap_err()),
                    "serialize Steel worker frame: Steel worker frame exceeds 96 MiB"
                );
                assert_unsent(&mut w, StageFailure::Cap);
                assert!(w.frames.as_ref().unwrap().is_empty());
            }
            assert_eq!(w.value("calls").unwrap().result.unwrap(), 1);
            assert_recovery(&mut w, pid);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn describe_stage_deadlines() {
    use Observation::*;
    let mut w = history();
    let start = Instant::now();
    let clock = Arc::new(Mutex::new((start, Vec::new())));
    let trace = clock.clone();
    w.observe(move |event| {
        let mut state = trace.lock().unwrap();
        let now = state.0;
        match event {
            Now => (),
            Time(t, d) => {
                assert_eq!(now, t);
                assert!(matches!(d.duration_since(t).as_secs(), 20 | 23));
            },
            Read | Blocked => (),
            // Header and body (and any retries) check the same deadline.
            Send(_) if state.1.last() == Some(&(now, event)) => (),
            _ => state.1.push((now, event)),
        }
        if matches!(event, Stage(..)) {
            state.0 += Duration::from_secs(7);
        }
        if matches!(event, Receive(_)) {
            state.0 += Duration::from_secs(3);
        }
        if start.elapsed() >= DEADLINE {
            return start + 4 * DEADLINE;
        }
        state.0
    });
    w.probe = Some(Probe {
        capture_wire: true,
        ..Default::default()
    });
    assert!(!w.group().describe(json!({})).unwrap().result.unwrap());
    {
        let mut state = clock.lock().unwrap();
        assert_eq!(state.0, start + Duration::from_secs(10));
        state.0 += Duration::from_secs(40);
    }
    assert!(w
        .group()
        .describe_names()
        .unwrap()
        .result
        .unwrap()
        .is_empty());
    let state = clock.lock().unwrap();
    assert_eq!(state.0, start + Duration::from_secs(60));
    let mut expected = vec![];
    for (offset, name) in [(0, "Describe"), (50, "DescribeNames")] {
        let origin = start + Duration::from_secs(offset);
        let sent = origin + Duration::from_secs(7);
        let deadline = origin + Duration::from_secs(30);
        expected.extend([
            (origin, Budget(origin, deadline)),
            (origin, Stage("Call", name)),
            (sent, Encoded),
            (sent, Send(deadline)),
            (sent, Receive(deadline)),
            (sent + Duration::from_secs(3), Validated),
        ]);
    }
    assert_eq!(state.1, expected);
    let probe = w.probe.as_ref().unwrap();
    assert_eq!(
        probe.stages[0].frame,
        Some(legacy_frame(
            r#"{"Call":{"DescribePaneV1":{"configuration":{}}}}"#
        ))
    );
    assert_eq!(
        probe.stages[1].frame,
        Some(legacy_frame(r#"{"Call":"DescribeNames"}"#))
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn describe_expiry_reaps_each_stage() {
    for pane in [true, false] {
        for expire in [false, true] {
            let mut w = history();
            let pid = w.process_id();
            if !pane {
                assert!(!w.group().describe(json!({})).unwrap().result.unwrap());
            }
            let start = Instant::now();
            let edge = start + DEADLINE
                - if expire {
                    Duration::ZERO
                } else {
                    Duration::from_nanos(1)
                };
            let clock = Arc::new(Mutex::new((start, false)));
            let trace = clock.clone();
            w.observe(move |event| {
                let mut state = trace.lock().unwrap();
                if start.elapsed() >= DEADLINE {
                    return start + DEADLINE;
                }
                match event {
                    Observation::Read => state.0 = edge,
                    Observation::Time(t, d) if t == edge => {
                        assert_eq!(d, start + DEADLINE);
                        state.1 = true;
                    },
                    Observation::Validated => assert!(!expire),
                    _ => (),
                }
                state.0
            });
            let result = if pane {
                w.group().describe(json!({})).map(|o| o.result.unwrap())
            } else {
                w.group()
                    .describe_names()
                    .map(|o| !o.result.unwrap().is_empty())
            };
            assert!(clock.lock().unwrap().1);
            if expire {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "Steel worker exceeded 30 second deadline"
                );
                assert!(w.failed);
                reaped(pid);
                assert!(w.describe_names().is_err());
            } else {
                assert!(!result.unwrap());
                w.observer = None;
                assert_recovery(&mut w, pid);
            }
        }
    }

    // The pane is complete. After the guest has entered discovery and the
    // marker reply has been sent, let a stalled read consume the entire budget.
    let mut w = history();
    let pid = w.process_id();
    w.eval(
        r#"(define (spin) (spin))
      (set! yinz-worker-names (lambda () (yinz-command "entered") (spin)))"#,
    )
    .unwrap()
    .result
    .unwrap();
    assert!(!w.group().describe(json!({})).unwrap().result.unwrap());
    let start = Instant::now();
    let clock = Arc::new(Mutex::new((false, false)));
    let trace = clock.clone();
    w.observe(move |event| {
        let mut observed = trace.lock().unwrap();
        match event {
            Observation::HostEnd(_) => observed.0 = true,
            Observation::Blocked if observed.0 => observed.1 = true,
            Observation::Validated => panic!("no terminal reply"),
            _ => (),
        }
        if observed.1 || start.elapsed() >= DEADLINE {
            start + DEADLINE
        } else {
            start
        }
    });
    assert_eq!(
        w.group().describe_names().unwrap_err().to_string(),
        "Steel worker exceeded 30 second deadline"
    );
    assert_eq!(*clock.lock().unwrap(), (true, true));
    reaped(pid);
    assert!(w.describe_names().is_err());
}

fn acting_client() -> Actor {
    Actor {
        id: 7,
        generation: Some("11111111-1111-1111-1111-111111111111".into()),
    }
}

fn check_transfer(worker: &mut WorkerRuntime, tag: u8, literal: &str, nested: bool) {
    let probe = worker.probe.take().unwrap();
    assert_eq!(probe.exchanges, 1);
    assert_eq!(probe.stages.len(), 1 + usize::from(nested));
    let expected = [
        b"YZA1".as_slice(),
        &[tag, 0, 0, 0, 7],
        &[17; 16],
        &legacy_frame(literal),
    ]
    .concat();
    assert_eq!(probe.call_sent.unwrap().bytes_written, expected.len());
    assert_eq!(probe.written[..expected.len()], expected);
    if nested {
        assert_eq!(probe.stages[1].phase, Stage::HostReply);
        assert_eq!(
            probe.written[expected.len()..],
            legacy_frame(r#"{"HostReply":{"Ok":null}}"#)
        );
    } else {
        assert_eq!(probe.written.len(), expected.len());
    }
}

fn boundary_call(load: Option<bool>) {
    let mut w = WorkerRuntime::historical(|actor, _, command| {
        assert_eq!(actor, Some(acting_client()));
        assert_eq!(command, "probe");
        Ok(Value::Null)
    })
    .unwrap();
    w.eval(
        r#"(define entries 0) (define bodies 0)
      (define enter yinz-async-enter)
      (set! yinz-async-enter (lambda (a) (set! entries (+ entries 1)) (enter a)))
      (define (run text)
        (unless (equal? text "x") (error "changed input"))
        (set! bodies (+ bodies 1)) (yinz-command "probe") #f)
      (define (load c) (run (hash-ref c "x")))
      (define (pipe p) (run (hash-ref p "payload")))"#,
    )
    .unwrap()
    .result
    .unwrap();
    let pid = w.process_id();
    let literal = match load {
        Some(true) => r#"{"Call":{"Ldr1":{"x":"x"}}}"#,
        Some(false) => r#"{"Call":{"Load":{"x":"x"}}}"#,
        None => {
            r#"{"Call":{"Pipe":{"source":"Keybind","name":"x","payload":"x","args":{},"is_private":false,"pane_id":null}}}"#
        },
    };
    let mut group = w.group();
    for (text, inject) in [("xx", false), ("x", true), ("x", false)] {
        group.probe = Some(Probe {
            capture_wire: true,
            call_limit: Some(literal.len()),
            synthetic_len: inject.then_some(PAYLOAD_CAP + 1),
            ..Default::default()
        });
        let before = group.group;
        let request = group.acting(Entry::Enter(acting_client()));
        let result = match load {
            Some(initial) => request.load(json!({"x":text}), initial),
            None => {
                use yinz_types::data::{PipeMessage, PipeSource};
                let pipe =
                    PipeMessage::new(PipeSource::Keybind, "x", &Some(text.into()), &None, false);
                request.pipe(json!(pipe))
            },
        };
        if inject || text == "xx" {
            assert_eq!(
                format!("{:#}", result.unwrap_err()),
                "serialize Steel worker frame: Steel worker frame exceeds 96 MiB"
            );
            let probe = group.probe.take().unwrap();
            assert_eq!(probe.exchanges, 0);
            assert!(probe.written.is_empty());
            assert_eq!(probe.io, PipeActivity::default());
            assert_eq!(group.group, before);
            assert!(!group.failed());
        } else {
            result.unwrap().result.unwrap();
            check_transfer(&mut group, 2, literal, true);
        }
    }
    assert_eq!(group.process_id(), pid);
    for name in ["entries", "bodies"] {
        assert_eq!(group.value(name).unwrap().result.unwrap(), 1);
    }
}

#[test]
fn actor_call_load_boundary() {
    boundary_call(Some(false));
    boundary_call(Some(true));
}
#[test]
fn actor_call_pipe_boundary() {
    boundary_call(None);
}

#[test]
fn actor_call_unsent() {
    let mut w = history();
    let pid = w.process_id();
    let mut g = w.group();
    let enter = Entry::Enter(acting_client());
    let restore = Entry::Restore(acting_client());
    // Refusal before the first exchange cannot create a Poll continuation.
    let before = g.group;
    g.probe = Some(Probe {
        capture_wire: true,
        source_len: Some(MAX_SOURCE_BYTES + 1),
        ..Default::default()
    });
    let error = g.acting(enter.clone()).eval("42").unwrap_err();
    assert_eq!(error.to_string(), "Steel source exceeds 8 MiB");
    let probe = g.probe.take().unwrap();
    assert_eq!(probe.exchanges, 0);
    assert!(probe.stages.is_empty() && probe.written.is_empty());
    assert_eq!(probe.io, PipeActivity::default());
    assert!(!g.failed());
    assert_eq!(g.group, before);
    g.probe = Some(Probe {
        capture_wire: true,
        ..Default::default()
    });
    g.acting(restore.clone())
        .repl_poll()
        .unwrap()
        .result
        .unwrap();
    check_transfer(&mut g, 4, r#"{"Call":"Tick"}"#, false);
    g.eval("(define saved 42)").unwrap().result.unwrap();
    for test in 0..5 {
        let before = g.group;
        g.probe = Some(Probe {
            capture_wire: true,
            fault: (test < 2).then_some(Stage::Call),
            ..Default::default()
        });
        let error = match test {
            0 => g.acting(restore.clone()).repl_poll().unwrap_err(),
            1 => g.acting(enter.clone()).tick().unwrap_err(),
            2 => g
                .acting(Entry::Enter(Actor {
                    id: 7,
                    generation: Some("invalid".into()),
                }))
                .tick()
                .unwrap_err(),
            3 => g
                .eval_request(
                    "0",
                    Some(Path::new(std::ffi::OsStr::from_bytes(b"\xff"))),
                    None,
                    Some(enter.clone()),
                )
                .unwrap_err(),
            _ => g.acting(restore.clone()).update(json!(null)).unwrap_err(),
        };
        let probe = g.probe.take().unwrap();
        assert_eq!(probe.io, PipeActivity::default());
        assert_eq!(probe.exchanges, 0);
        assert!(probe.written.is_empty());
        assert_eq!(g.group, before);
        assert!(!g.failed());
        if test < 2 {
            assert_reserve_error(&error, &probe.stages[0]);
        }
        assert_eq!(
            g.acting(enter.clone())
                .eval("saved")
                .unwrap()
                .result
                .unwrap(),
            ["42"]
        );
        assert_eq!(g.process_id(), pid);
    }
}

#[test]
fn actor_call_real_worker() {
    let mut w = history();
    let mut g = w.group();
    for (tag, op) in [
        (2, r#"{"Call":"Tick"}"#),
        (2, r#"{"Next":"Tick"}"#),
        (4, r#"{"Poll":"Tick"}"#),
    ] {
        g.probe = Some(Probe {
            capture_wire: true,
            ..Default::default()
        });
        if tag == 4 {
            g.acting(Entry::Restore(acting_client()))
                .repl_poll()
                .unwrap()
                .result
                .unwrap();
        } else {
            g.acting(Entry::Enter(acting_client()))
                .tick()
                .unwrap()
                .result
                .unwrap();
        }
        check_transfer(&mut g, tag, op, false);
    }
    assert_eq!(
        g.value("%async-actor").unwrap().result.unwrap(),
        acting_client().into_sdk()
    );
    drop(g);

    // Never accept unsolicited, unnecessarily compact or redundant pairs.
    let entry = || Arm::Ent("entry".into());
    for (prefix, terminal, acting) in [
        (None, entry(), false),
        (None, entry().compact().unwrap(), true),
        (Some(entry()), Arm::Prefixed, true),
        (Some(entry()), entry(), true),
        (None, Arm::Prefixed, true),
    ] {
        assert!(Charges::default()
            .finish(
                ResultKind::Render,
                prefix,
                Finished::empty(terminal),
                acting
            )
            .is_err());
    }
    let mut charges = Charges {
        display: 5,
        escaped: 6,
        ..Default::default()
    };
    let failure = charges
        .finish(ResultKind::Render, None, Finished::empty(entry()), true)
        .unwrap();
    assert!(failure.entry_failed && failure.result.is_err());
    assert_eq!((charges.display, charges.escaped), (5, 6));
    let body = charges
        .finish(
            ResultKind::Render,
            None,
            Finished::empty(Arm::Err(FinishedError::Message("body".into()))),
            true,
        )
        .unwrap();
    assert!(!body.entry_failed && body.result.is_err());
    assert_eq!((charges.display, charges.escaped), (0, 0));
}

thread_local! {
    pub(super) static START_TRACE: std::cell::Cell<Option<Trace>> = const { std::cell::Cell::new(None) };
}

fn initialize_parent(worker: &mut WorkerRuntime) -> tempfile::TempDir {
    initialize_with(worker, "(void)")
}

fn initialize_with(worker: &mut WorkerRuntime, source: &str) -> tempfile::TempDir {
    initialize_captures(worker, source).0
}

fn initialize_captures(
    worker: &mut WorkerRuntime,
    source: &str,
) -> (tempfile::TempDir, String, String) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap().join("entry.scm");
    let location = v1::RunPluginLocation::File(path.clone());
    let identity = Initialization {
        plugin: v1::Plugin {
            id: 1,
            location: location.clone(),
            generation: 1,
        },
        role: v1::Role::Parent,
        server: v1::ServerMetadata {
            binary: "yinz".into(),
            session: None,
            incarnation: None,
        },
    };
    let params = SourceParams {
        entry: path.clone(),
        repository_root: None,
        location,
    };
    let result = worker.initialize(identity, source, &path, params).unwrap();
    result.result.unwrap();
    (root, result.output, result.logs)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_session(
    native: bool,
    role: v1::Role,
    source: &str,
) -> (
    tempfile::TempDir,
    WorkerRuntime,
    Outcome<Vec<String>, EvalError>,
) {
    let w = if native {
        WorkerRuntime::owned_test(
            &super::super::tests::binary(),
            |_, _, cmd| Ok(cmd),
            |_| Ok(()),
        )
        .unwrap()
    } else {
        worker()
    };
    assert_eq!(w.native, native);
    initialize_session(w, role, source)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn initialize_session(
    mut w: WorkerRuntime,
    role: v1::Role,
    source: &str,
) -> (
    tempfile::TempDir,
    WorkerRuntime,
    Outcome<Vec<String>, EvalError>,
) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap().join("main.scm");
    std::fs::write(&path, source).unwrap();
    let params = super::super::tests::file_params(path.clone());
    let identity = Initialization {
        plugin: v1::Plugin {
            id: 3,
            generation: 7,
            location: params.location.clone(),
        },
        role,
        server: v1::ServerMetadata {
            binary: "yinz".into(),
            session: None,
            incarnation: None,
        },
    };
    let outcome = w.initialize(identity, source, &path, params).unwrap();
    (root, w, outcome)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn ordinary_wire(native: bool) {
    let source = r#"
    (yinz-declare-pane)
    (define count 0)
    (define (load c) (void))
    (define (update event) (set! count (+ count 1)) (display count) (yinz-log "log") #f)
    (yinz-register-workers (hash "task" (lambda (name payload) (display payload) (yinz-log "log"))))
    "#;
    for worker_role in [false, true] {
        let role = if worker_role {
            v1::Role::Worker(v1::Worker {
                name: "task".into(),
            })
        } else {
            v1::Role::Parent
        };
        let startup = Arc::new(Mutex::new([vec![], vec![]]));
        let sink = startup.clone();
        START_TRACE.set(Some(Arc::new(move |write, bytes| {
            sink.lock().unwrap()[usize::from(write)].extend_from_slice(bytes)
        })));
        let (_root, mut w, init) = v1_session(native, role, source);
        init.result.unwrap();
        let pid = w.process_id();
        let actor = acting_client();
        let operation = if worker_role {
            assert_eq!(w.checkpoint, native);
            assert!(!w.bind_worker("task".into()).unwrap().result.unwrap().busy);
            json!({"Message":{"name":"job","payload":"1"}})
        } else {
            assert!(w.describe(json!({})).unwrap().result.unwrap());
            assert_eq!(w.describe_names().unwrap().result.unwrap(), ["task"]);
            w.acting(Entry::Enter(actor.clone()))
                .load(json!({}), true)
                .unwrap()
                .result
                .unwrap();
            w.acting(Entry::Enter(actor.clone()))
                .tick()
                .unwrap()
                .result
                .unwrap();
            json!({"Update":{"event":"InputReceived"}})
        };
        let [read, write] = std::mem::take(&mut *startup.lock().unwrap());
        let mut input = write.as_slice();
        let mut output = read.as_slice();
        let hello = STEEL_CODEC.read_json::<Value>(&mut input).unwrap();
        let ready = STEEL_CODEC.read_json::<Value>(&mut output).unwrap();
        assert_eq!(hello["Hello"]["exchange_id"], 1);
        assert_eq!(hello["Hello"]["versions"], json!([1]));
        assert_eq!(
            hello["Hello"]["limits"],
            json!({"max_frame":100663296,"stderr_bound":65536,"call_deadline":30000})
        );
        assert_eq!(
            hello["Hello"]["host"]["extensions"],
            if native {
                json!(["yinz-steel-native/1"])
            } else {
                Value::Null
            }
        );
        assert_eq!(ready["Ready"]["exchange_id"], 1);
        assert_eq!(ready["Ready"]["version"], 1);
        assert_eq!(ready["Ready"]["runner"]["name"], "steel");
        let mut caps = vec!["render", "pipe", "palette", "web", "workers", "eval"];
        if native {
            caps.push("yinz-steel-native/1")
        }
        assert_eq!(ready["Ready"]["capabilities"], json!(caps));
        let init = STEEL_CODEC.read_json::<Value>(&mut input).unwrap();
        assert_eq!(init["Initialize"]["exchange_id"], 2);
        assert_eq!(init["Initialize"]["plugin"]["generation"], 7);
        assert_eq!(init["Initialize"]["runner"]["source"], source);
        assert_eq!(
            init["Initialize"]["role"],
            if worker_role {
                json!({"worker":{"name":"task"}})
            } else {
                json!("parent")
            }
        );
        if native && worker_role {
            for (bytes, next) in [(&mut output, 0u64), (&mut input, 3)] {
                assert_eq!(&bytes[..4], b"YZC1");
                assert_eq!(&bytes[4..12], &2u64.to_be_bytes());
                assert_eq!(&bytes[12..20], &next.to_be_bytes());
                *bytes = &bytes[20..];
                let part = STEEL_CODEC.read_json::<Value>(bytes).unwrap();
                assert_eq!(
                    part,
                    if next == 0 {
                        json!({"Evaluated":{"output":"","diagnostics":""}})
                    } else {
                        json!({"ContinueInit":null})
                    }
                );
            }
        }
        let initialized = STEEL_CODEC.read_json::<Value>(&mut output).unwrap();
        assert_eq!(
            initialized["Finished"]["exchange_id"],
            if native && worker_role { 3 } else { 2 }
        );
        assert_eq!(initialized["Finished"]["value"], json!({"Ok":"Unit"}));
        if !worker_role {
            for (id, kind) in [
                (3, "Describe"),
                (4, "DescribeNames"),
                (5, "Load"),
                (6, "Tick"),
            ] {
                let call = STEEL_CODEC.read_json::<Value>(&mut input).unwrap();
                let op = &call["Call"]["operation"];
                assert!(op == kind || op.get(kind).is_some());
                assert_eq!(call["Call"]["exchange_id"], id);
                assert_eq!(
                    STEEL_CODEC.read_json::<Value>(&mut output).unwrap()["Finished"]["exchange_id"],
                    id
                );
            }
        }
        assert!(input.is_empty() && output.is_empty());
        let grant = w.wire.as_ref().unwrap().next_id().unwrap();
        let io = Arc::new(Mutex::new([vec![], vec![]]));
        let sink = io.clone();
        w.trace_wire(move |write, bytes| {
            sink.lock().unwrap()[usize::from(write)].extend_from_slice(bytes)
        });
        let call = w.acting(Entry::Enter(actor.clone()));
        let reply = if worker_role {
            call.worker_message("job".into(), "1".into())
        } else {
            call.update(json!("InputReceived"))
        }
        .unwrap();
        reply.result.unwrap();
        assert_eq!(reply.output, "1");
        assert_eq!(reply.logs, "log\n");
        let [read, write] = &*io.lock().unwrap();
        let decode = |bytes: &Vec<u8>| {
            assert_eq!(&bytes[..4], &((bytes.len() - 4) as u32).to_be_bytes());
            serde_json::from_slice::<Value>(&bytes[4..]).unwrap()
        };
        assert_eq!(
            decode(write),
            json!({"Call":{"exchange_id":grant,"actor":actor,"generation":7,"operation":operation}})
        );
        let mut expected = json!({"Finished":{"exchange_id":grant,"value":{"Ok":"Unit"},"output":"1","diagnostics":"log\n","loaded":!worker_role,"render_requested":false}});
        if worker_role {
            expected["Finished"]["busy"] = json!(false)
        }
        assert_eq!(decode(read), expected);
        assert_eq!(w.process_id(), pid);
        assert!(w.transport.0.pending().is_empty());
        assert_eq!(w.transport.0.cursor(), (0, 0, None));
    }
}
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_strict_steel_wire() {
    ordinary_wire(false)
}
#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_native_ordinary_wire() {
    ordinary_wire(true)
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_strict_named_phases_and_bind_failure() {
    for failure in [false, true] {
        let source = format!(
            r#"
        (display "eval")(yinz-log "module")
        (yinz-register-workers (hash "task" (lambda (a b) (void))))
        (define bind yinz-worker-bind)
        (set! yinz-worker-bind (lambda (name) (display "bind")(yinz-log "binding")(bind name) {}))
        "#,
            if failure {
                r#"(error "bind failed")"#
            } else {
                "json-null"
            }
        );
        let (_root, mut w, eval) = v1_session(
            false,
            v1::Role::Worker(v1::Worker {
                name: "task".into(),
            }),
            &source,
        );
        eval.result.unwrap();
        assert_eq!(
            (eval.output.as_str(), eval.logs.as_str()),
            ("eval", "module\n")
        );
        let binding = w.bind_worker("task".into()).unwrap();
        assert_eq!(
            (binding.output.as_str(), binding.logs.as_str()),
            ("bind", "binding\n")
        );
        if failure {
            assert!(binding
                .result
                .unwrap_err()
                .to_string()
                .contains("bind failed"))
        } else {
            assert!(!binding.result.unwrap().busy)
        }
        assert_eq!(w.wire.as_ref().unwrap().current(), 2);
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn reduced(native: bool, host: Host) -> WorkerRuntime {
    WorkerRuntime::reduced_test(native, host, |_| Ok(())).unwrap()
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_matched_named_capture_fallback() {
    for native in [false, true] {
        for failure in [false, true] {
            let mut w = reduced(native, Box::new(|_, _, _| panic!("forbidden")));
            let root = tempfile::tempdir().unwrap();
            let path = root.path().canonicalize().unwrap().join("task.scm");
            let params = super::super::tests::file_params(path.clone());
            let identity = Initialization {
                plugin: v1::Plugin {
                    id: 7,
                    generation: 29,
                    location: params.location.clone(),
                },
                role: v1::Role::Worker(v1::Worker {
                    name: "task".into(),
                }),
                server: v1::ServerMetadata {
                    binary: "yinz".into(),
                    session: None,
                    incarnation: None,
                },
            };
            let source = format!(
                r#"
                (define s (make-string 1024 (integer->char 0)))
                (display s) (yinz-log "logA")
                (yinz-register-workers (hash "task" (lambda (a b) (void))))
                (define original yinz-worker-bind)
                (set! yinz-worker-bind (lambda (name) (original name) (display s) (yinz-log "logB") {}))
            "#,
                if failure {
                    r#"(error "bind failed")"#
                } else {
                    "json-null"
                }
            );
            let trace = Arc::new(Mutex::new(Vec::new()));
            let sink = trace.clone();
            w.trace_wire(move |write, bytes| {
                if !write {
                    sink.lock().unwrap().extend_from_slice(bytes)
                }
            });
            let result = w.initialize(identity, &source, &path, params).unwrap();
            result.result.unwrap();
            assert_eq!(result.output, "\0".repeat(1024));
            assert_eq!(result.logs, "logA\n");
            assert_eq!(w.checkpoint, native);
            let bind = w.bind_worker("task".into()).unwrap();
            assert_eq!(bind.output, "\0".repeat(1024));
            assert_eq!(bind.logs, "logB\n");
            assert_eq!(bind.result.is_err(), failure);
            if let Err(err) = bind.result {
                assert!(err.to_string().contains("bind failed"));
                assert!(w.failed);
                assert!(w.acting(Entry::Enter(acting_client())).tick().is_err());
                reaped(w.process_id());
            }
            let bytes = trace.lock().unwrap();
            if native {
                assert!(bytes.starts_with(b"YZC1"))
            } else {
                let mut slice = bytes.as_slice();
                let terminal: Value = STEEL_CODEC.read_json(&mut slice).unwrap();
                assert!(slice.is_empty());
                assert_eq!(
                    terminal["Finished"]["output"]["base64_utf8"]
                        .as_str()
                        .unwrap()
                        .len(),
                    1368
                );
                assert_eq!(
                    terminal["Finished"]["worker_init"]["eval"]["output"],
                    terminal["Finished"]["output"]
                );
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn record_wire(worker: &mut WorkerRuntime) -> Arc<Mutex<[Vec<u8>; 2]>> {
    let trace = Arc::new(Mutex::new([vec![], vec![]]));
    let sink = trace.clone();
    worker
        .trace_wire(move |write, b| sink.lock().unwrap()[usize::from(write)].extend_from_slice(b));
    trace
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_native_edge_wire_and_return_to_public() {
    let mut w = reduced(true, Box::new(|_, _, _| panic!()));
    let _dir = initialize_parent(&mut w);
    let trace = record_wire(&mut w);
    let entry = Entry::Enter(acting_client());
    let cfg = json!({"k":"x".repeat(8192-18-8)});
    w.acting(entry.clone())
        .load(cfg.clone(), false)
        .unwrap()
        .result
        .unwrap();
    w.acting(entry).tick().unwrap().result.unwrap();
    let bytes = trace.lock().unwrap();
    let write = &bytes[1];
    assert_eq!(&write[..4], b"YZC1");
    assert_eq!(&write[4..12], &3u64.to_be_bytes());
    assert_eq!(&write[12..20], &[0; 8]);
    assert_eq!(&write[20..24], b"YZA1");
    assert_eq!(&write[45..49], &8192u32.to_be_bytes());
    let mut rest = &write[45..];
    assert_eq!(
        STEEL_CODEC.read_json::<Value>(&mut rest).unwrap(),
        json!({"Call":{"Load":cfg}})
    );
    assert_eq!(
        STEEL_CODEC.read_json::<Value>(&mut rest).unwrap(),
        json!({"Call":{"exchange_id":4,"generation":1,"actor":acting_client(),"operation":"Tick"}})
    );
    assert!(rest.is_empty());
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_native_exact_fit_describe_and_load() {
    let mut w = reduced(true, Box::new(|_, _, _| panic!()));
    let _dir = initialize_with(
        &mut w,
        r#"(define (intact? cfg)
              (equal? (hash-ref cfg "x") (make-string 8138 #\x)))
           (set! yinz-pane-declared? intact?)
           (define (load cfg) (unless (intact? cfg) (error "changed configuration")))"#,
    );
    let cfg = json!({"x":"x".repeat(8138)});
    assert_eq!(46 + protocol::tests::encoded_size(&cfg), 8192);
    assert!(w.describe(cfg.clone()).unwrap().result.unwrap());
    w.acting(Entry::Enter(acting_client()))
        .load(cfg, true)
        .unwrap()
        .result
        .unwrap();
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_native_repl_compact_captures_keep_session() {
    let mut w = reduced(true, Box::new(|_, _, _| panic!()));
    let _dir = initialize_with(
        &mut w,
        "(define zeros (make-string 1366 (integer->char 0)))",
    );
    let pid = w.process_id();
    // Six JSON bytes per NUL exceed the 8192-byte frame within the 2048-byte display budget.
    let mut group = w.group();
    let eval = group
        .acting(Entry::Enter(acting_client()))
        .eval(
            r#"(begin (display "kept")
            (%async-enqueue %async-client #f (lambda () (display zeros))) 42)"#,
        )
        .unwrap();
    assert_eq!(eval.result.unwrap(), ["42"]);
    assert_eq!(eval.output, "kept");
    let poll = group
        .acting(Entry::Restore(acting_client()))
        .repl_poll()
        .unwrap();
    poll.result.unwrap();
    assert_eq!(poll.output, "\0".repeat(1366));
    drop(group);
    let eval = w
        .acting(Entry::Enter(acting_client()))
        .eval("(begin (display zeros) 42)")
        .unwrap();
    assert!(eval.eval_limit);
    assert_eq!(
        eval.result.unwrap_err().to_string(),
        protocol::FINISHED_LIMIT_MESSAGE
    );
    assert_recovery(&mut w, pid);
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_confined_unsent_and_reuse() {
    for native in [false, true] {
        let (_root, mut w, init) = v1_session(native, v1::Role::Parent, "(define saved 42)");
        init.result.unwrap();
        let pid = w.process_id();
        let trace = record_wire(&mut w);
        let mut group = w.group();
        let actor = Entry::Enter(acting_client());
        assert!(group
            .acting(actor.clone())
            .load(json!({"bad":42}), false)
            .is_err());
        assert!(group
            .acting(actor.clone())
            .worker_event(json!("InputReceived"))
            .is_err());
        assert!(trace.lock().unwrap().iter().all(Vec::is_empty));
        assert!(!group.failed());
        assert_eq!(
            group.acting(actor).eval("saved").unwrap().result.unwrap(),
            ["42"]
        );
        assert_eq!(group.process_id(), pid);
        assert_eq!(group.wire.as_ref().unwrap().current(), 3);
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_confined_actor_load_pipe_and_poll() {
    for native in [false, true] {
        let (_root, mut w, init) = v1_session(
            native,
            v1::Role::Parent,
            r#"(define (load cfg) (display "load")) (define (pipe msg) (display "pipe") #f)"#,
        );
        init.result.unwrap();
        let trace = record_wire(&mut w);
        let mut group = w.group();
        let entry = Entry::Enter(acting_client());
        let load = group.acting(entry.clone()).load(json!({}), false).unwrap();
        load.result.unwrap();
        assert_eq!(load.output, "load");
        let pipe = group.acting(entry).pipe(json!({"name":"hi"})).unwrap();
        pipe.result.unwrap();
        assert_eq!(pipe.output, "pipe");
        group
            .acting(Entry::Restore(acting_client()))
            .repl_poll()
            .unwrap()
            .result
            .unwrap();
        let buf = trace.lock().unwrap();
        let mut rest = buf[1].as_slice();
        for (grant, operation, form) in [
            (
                3,
                json!({"Load":{"configuration":{},"initial_render":false}}),
                Value::Null,
            ),
            (
                4,
                json!({"Pipe":{"message":{"name":"hi"}}}),
                json!("continue"),
            ),
            (5, json!("Tick"), json!("reset_display")),
        ] {
            let msg = STEEL_CODEC.read_json::<Value>(&mut rest).unwrap();
            assert_eq!(msg["Call"]["actor"], json!(acting_client()));
            assert_eq!(msg["Call"]["exchange_id"], grant);
            assert_eq!(msg["Call"]["operation"], operation);
            assert_eq!(msg["Call"]["group"], form);
            assert_eq!(
                msg["Call"]["entry"],
                if grant == 5 {
                    json!("restore")
                } else {
                    Value::Null
                }
            );
        }
        assert!(rest.is_empty());
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_reduced_eval_value_admission() {
    for native in [false, true] {
        let mut w = reduced(native, Box::new(|_, _, _| panic!()));
        let _dir = initialize_parent(&mut w);
        let pid = w.process_id();
        // Each formatted string includes two quotes. Check the individual
        // formatter and the cumulative budget independently of display.
        for (source, expected) in [
            (r#"(make-string 2046 #\x)"#, vec![2048]),
            (
                r#"(make-string 1022 #\x) (make-string 1022 #\y)"#,
                vec![1024, 1024],
            ),
            (r#"(make-string 2047 #\x)"#, vec![]),
            (r#"(make-string 1022 #\x) (make-string 1023 #\y)"#, vec![]),
        ] {
            let result = w
                .acting(Entry::Enter(acting_client()))
                .eval(&format!(r#"(display "kept") {source}"#))
                .unwrap();
            assert_eq!(result.output, "kept");
            assert!(!result.eval_limit && !result.entry_failed);
            if expected.is_empty() {
                let error = result.result.unwrap_err();
                assert!(
                    format!("{error:#}").contains("Steel values exceed"),
                    "{error:#}"
                );
            } else {
                let values = result.result.unwrap();
                assert_eq!(values.iter().map(String::len).collect::<Vec<_>>(), expected);
            }
        }
        assert_recovery(&mut w, pid);
    }

    // Exercise the receiving side independently. A correct runner never
    // transmits an over-budget vector, even if the envelope would fit.
    let limits = super::super::compat::Limits::REDUCED;
    for extra in [0, 1] {
        let arm = |ch: &str| {
            Arm::Ok(Output::Eval(crate::EvalOutput {
                values: vec![ch.repeat(1024), ch.repeat(1024 + extra)],
                output: String::new(),
            }))
        };
        let accepted = extra == 0;
        let finished = Finished::empty(arm("x"));
        assert!(v1::measure(&finished).unwrap() < 8192);
        assert_eq!(
            Charges::default()
                .finish_inner(ResultKind::Eval, None, finished, true, true, limits)
                .is_ok(),
            accepted
        );
        assert_eq!(
            arm("x")
                .validate(ResultKind::Eval, true, limits.eval)
                .is_ok(),
            accepted
        );
        assert_eq!(
            arm("\0").compact().unwrap().decode(limits.eval).is_ok(),
            accepted
        );
        assert_eq!(
            protocol::layout_with(&arm("x"), 0, "", &Logs::Plain(String::new()), limits).is_ok(),
            accepted
        );
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_reduced_profile_agreement_and_refusal() {
    for native in [true, false] {
        let mut w = reduced(native, Box::new(|_, _, _| panic!()));
        let _dir = initialize_parent(&mut w);
        let pid = w.process_id();
        let trace = record_wire(&mut w);
        let n = 8192 - 18 - 8 + usize::from(native);
        assert!(w
            .acting(Entry::Enter(acting_client()))
            .load(json!({"k":"x".repeat(n)}), false)
            .is_err());
        assert!(trace.lock().unwrap()[1].is_empty());
        assert_recovery(&mut w, pid);
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_split_initialize_and_root_failures() {
    let mut parent = reduced(true, Box::new(|_, _, _| panic!()));
    let trace = record_wire(&mut parent);
    let (_root, output, logs) = initialize_captures(
        &mut parent,
        r#"(display (make-string 1200 (integer->char 0)))
           (yinz-raw-display (make-string 200 (integer->char 0)) yinz-log-port)"#,
    );
    assert_eq!(output, "\0".repeat(1200));
    assert_eq!(logs, "\0".repeat(200));
    assert!(trace.lock().unwrap()[0].starts_with(b"YZC1"));
    let pid = parent.process_id();
    assert_recovery(&mut parent, pid);
    for valid in [true, false] {
        let mut w = reduced(true, Box::new(|_, _, _| panic!()));
        let trace = record_wire(&mut w);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = if valid {
            root.join("entry.scm")
        } else {
            root.join("missing/entry.scm")
        };
        let params = super::super::tests::file_params(path.clone());
        let identity = Initialization {
            plugin: v1::Plugin {
                id: 4,
                generation: 9,
                location: v1::RunPluginLocation::File(root.join("a".repeat(8100))),
            },
            role: v1::Role::Parent,
            server: v1::ServerMetadata {
                binary: "yinz".into(),
                session: None,
                incarnation: None,
            },
        };
        let result = w
            .initialize(identity, "(display 42)", &path, params)
            .unwrap();
        if valid {
            result.result.unwrap();
            assert_eq!(result.output, "42")
        } else {
            assert!(matches!(result.result, Err(EvalError::Setup(_))))
        }
        let bytes = trace.lock().unwrap();
        let mut rest = bytes[1].as_slice();
        for tag in ["SInit", "SMeta", "SRoot"] {
            assert_eq!(&rest[..4], b"YZC1");
            rest = &rest[20..];
            let part = STEEL_CODEC.read_json::<Value>(&mut rest).unwrap();
            assert!(part.get(tag).is_some());
            if tag == "SInit" {
                assert_eq!(part[tag]["location_ref"], 9)
            }
        }
        assert!(rest.is_empty());
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_mixed_nested_reply_limits() {
    for (native, over) in [(false, false), (true, false), (true, true)] {
        let mut w = reduced(
            native,
            Box::new(move |_, _, _| Ok(json!("x".repeat(8192 - 23 + usize::from(over))))),
        );
        let _dir = initialize_parent(&mut w);
        let pid = w.process_id();
        let trace = record_wire(&mut w);
        let out = w
            .acting(Entry::Enter(acting_client()))
            .eval(&format!("(string-length {CATCH_HOST_ERROR})"))
            .unwrap()
            .result
            .unwrap();
        let private = native && !over;
        assert_eq!(
            out,
            [if private { 8169 } else { FALLBACK.len() }.to_string()]
        );
        let data = trace.lock().unwrap();
        let mut rest = data[1].as_slice();
        let _: v1::HostMessage = STEEL_CODEC.read_json(&mut rest).unwrap();
        assert_eq!(rest.starts_with(b"YZC1"), private);
        if private {
            assert_eq!(rest.len(), 20 + 4 + 8192)
        } else {
            assert_eq!(
                STEEL_CODEC.read_json::<Value>(&mut rest).unwrap()["HostReply"]["reply"]["Err"],
                FALLBACK
            )
        }
        drop(data);
        assert_recovery(&mut w, pid);
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_mixed_terminal_pair_limits() {
    let mut w = reduced(true, Box::new(|_, _, _| panic!()));
    let _dir = initialize_parent(&mut w);
    let actor = Entry::Enter(acting_client());
    w.acting(actor.clone())
        .eval(r#"(define (render r c) (yinz-log "paired") (make-string 8161 #\x))"#)
        .unwrap()
        .result
        .unwrap();
    let trace = record_wire(&mut w);
    let render = w.acting(actor.clone()).render(4, 10).unwrap();
    assert_eq!(render.result.unwrap().frame.unwrap(), "x".repeat(8161));
    assert_eq!(render.logs, "paired\n");
    w.acting(actor).tick().unwrap().result.unwrap();
    let buf = trace.lock().unwrap();
    let mut rest = buf[0].as_slice();
    for tag in ["Prefix", "SFinish1"] {
        assert_eq!(&rest[..4], b"YZC1");
        rest = &rest[20..];
        assert!(STEEL_CODEC
            .read_json::<Value>(&mut rest)
            .unwrap()
            .get(tag)
            .is_some());
    }
    assert!(STEEL_CODEC
        .read_json::<Value>(&mut rest)
        .unwrap()
        .get("Finished")
        .is_some());
    assert!(rest.is_empty());
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_retained_partial_and_delayed_turns() {
    queued_forbidden_terminal();
    for bytes in [&b"\0"[..], b"\0\0\0", b"\0\0\0\x02{}", b"YZC1"] {
        let mut w = worker();
        let _dir = initialize_parent(&mut w);
        let pid = w.process_id();
        w.transport.seed(bytes);
        let trace = record_wire(&mut w);
        assert!(w.describe_names().is_err());
        assert!(w.failed);
        assert!(w.describe_names().is_err());
        assert!(trace.lock().unwrap()[1].is_empty());
        reaped(pid);
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_mode_selection_and_refusal() {
    let binary = super::super::tests::binary();
    let by_path = WorkerRuntime::launch(
        Launch::Strict(&binary),
        Default::default(),
        |_, _, _| panic!(),
        |_| Ok(()),
    )
    .unwrap();
    assert!(!by_path.native);
    assert!(by_path.image.is_none());
    assert!(!by_path
        .ready()
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == v1::NATIVE));
    let strict = worker();
    assert!(!strict
        .ready()
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == v1::NATIVE));
    let native = WorkerRuntime::owned_test(&binary, |_, _, _| panic!(), |_| Ok(())).unwrap();
    assert!(native
        .ready()
        .unwrap()
        .capabilities
        .iter()
        .any(|c| c == v1::NATIVE));
    assert!(
        WorkerRuntime::owned_test(Path::new("/usr/bin/true"), |_, _, _| panic!(), |_| Ok(()))
            .is_err()
    );
    for offer in [true, false] {
        assert!(v1::Session::negotiate(&v1::Hello::new(offer), v1::Ready::steel(!offer)).is_err());
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_ownership_interruption_and_transport_faults() {
    for native in [false, true] {
        let (_root, mut w, init) = v1_session(native, v1::Role::Parent, "(void)");
        init.result.unwrap();
        let pid = w.process_id();
        let trace = record_wire(&mut w);
        let handle = w.interruption_handle();
        handle.interrupt();
        assert!(w.describe_names().is_err());
        assert!(w.failed);
        assert!(trace.lock().unwrap()[1].is_empty());
        reaped(pid);
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_peer_faults_retire_before_retry() {
    for (mode, cause) in [
        ("stall", "exceeded 30 second deadline"),
        ("size", "frame exceeds 96 MiB"),
        ("stderr", "exceeded 30 second deadline"),
        ("exit", "Steel worker exited"),
        ("forbidden", "forbidden HostCall"),
        ("invalid", "unexpected runner result"),
        ("stale", "unexpected runner grant 3"),
    ] {
        let mut command = Command::new(std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap());
        command.arg(mode);
        let worker = WorkerRuntime::spawn_reporting(
            command,
            Box::new(|_, _, _| panic!("unexpected dispatch")),
            Reporter::default(),
            true,
            transport::Fixture::Normal,
            None,
        )
        .unwrap();
        let (_root, mut w, init) = initialize_session(worker, v1::Role::Parent, "(void)");
        init.result.unwrap();
        let tick = |w: &mut WorkerRuntime| w.acting(Entry::Enter(acting_client())).tick();
        if mode == "stale" {
            tick(&mut w).unwrap().result.unwrap();
        }
        if matches!(mode, "stall" | "stderr") {
            // The fixture writes one header byte after its finite diagnostic.
            // Advance only after that rendezvous, leaving the real timeout as a backstop.
            let expired = std::sync::atomic::AtomicBool::new(false);
            w.observe(move |event| {
                use std::sync::atomic::Ordering;
                if matches!(event, Observation::Read) {
                    expired.store(true, Ordering::Relaxed);
                }
                Instant::now()
                    + if expired.load(Ordering::Relaxed) {
                        DEADLINE
                    } else {
                        Duration::ZERO
                    }
            });
        }
        let pid = w.process_id();
        assert!(native_wait::live(pid.try_into().unwrap()), "{mode}");
        let trace = record_wire(&mut w);
        let error = if mode == "forbidden" {
            w.describe_names().unwrap_err()
        } else {
            tick(&mut w).unwrap_err()
        };
        assert!(format!("{error:#}").contains(cause), "{mode}: {error:#}");
        if mode == "stderr" {
            assert_eq!(w.diagnostics.ordinary(), b"short finite diagnostic");
        }
        // Inspect the live client before any retry, explicit retirement or Drop.
        assert!(w.failed, "{mode}");
        assert!(w.process.0.stopped(), "{mode}");
        assert!(w.process.0.reaped_status().is_some(), "{mode}");
        reaped(pid);
        let sent = trace.lock().unwrap()[1].len();
        assert!(sent > 0);
        assert!(tick(&mut w).is_err(), "{mode}");
        assert_eq!(trace.lock().unwrap()[1].len(), sent, "{mode}");
    }
}

#[test]
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn v1_startup_and_exchange_deadlines() {
    let cancel: Cancellation = Default::default();
    cancel[0].store(true, std::sync::atomic::Ordering::Release);
    let error = WorkerRuntime::launch(
        Launch::Strict(&super::super::tests::binary()),
        cancel,
        |_, _, _| panic!(),
        |_| Ok(()),
    )
    .err()
    .unwrap();
    let diagnostic = format!("{error:#}");
    assert!(
        diagnostic.contains("offers protocol [1]") && diagnostic.contains("interrupted"),
        "{diagnostic}"
    );
    let mut w = worker();
    let _dir = initialize_parent(&mut w);
    let pid = w.process_id();
    let origin = Instant::now();
    let time = Arc::new(Mutex::new(origin));
    w.observe(move |event| {
        let mut t = time.lock().unwrap();
        match event {
            Observation::Budget(start, end) => {
                assert_eq!((start, end), (origin, origin + Duration::from_secs(30)))
            },
            Observation::Encoded => *t += Duration::from_secs(31),
            _ => {},
        }
        *t
    });
    assert!(w.describe_names().is_err());
    assert!(w.failed);
    reaped(pid);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn queued_forbidden_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("peer");
    yinz_test_support::write_warm_script(
        &script,
        r#"exec python3 -I -S -c '
import json,struct,sys
def frame(msg):
    data=json.dumps(msg).encode()
    return struct.pack(">I",len(data))+data
def read():
    n,=struct.unpack(">I",sys.stdin.buffer.read(4))
    return json.loads(sys.stdin.buffer.read(n))
assert read()["Hello"]["exchange_id"]==1
sys.stdout.buffer.write(frame({"Ready":dict(exchange_id=1,version=1,runner=dict(name="peer",version="1"),capabilities=[])}))
sys.stdout.buffer.flush()
assert read()["Initialize"]["exchange_id"]==2
sys.stdout.buffer.write(frame({"HostCall":dict(exchange_id=2,permission_id=None,command="GetYinzVersion")})+
                        frame({"Finished":dict(exchange_id=2,value=dict(Ok="Unit"),output="",diagnostics="",render_requested=False,loaded=False)}))
sys.stdout.buffer.flush()
read()
'"#,
    );
    let mut w = WorkerRuntime::new(&script, |_, _, _| panic!("forbidden dispatch")).unwrap();
    let trace = record_wire(&mut w);
    let path = dir.path().canonicalize().unwrap().join("entry.scm");
    let params = super::super::tests::file_params(path.clone());
    let identity = Initialization {
        plugin: v1::Plugin {
            id: 1,
            generation: 1,
            location: params.location.clone(),
        },
        role: v1::Role::Parent,
        server: v1::ServerMetadata {
            binary: "yinz".into(),
            session: None,
            incarnation: None,
        },
    };
    let error = w.initialize(identity, "(void)", &path, params).unwrap_err();
    assert!(
        format!("{error:#}").contains("forbidden HostCall"),
        "{error:#}"
    );
    assert!(w.failed);
    reaped(w.process_id());
    let bytes = trace.lock().unwrap();
    let mut input = bytes[1].as_slice();
    let _: v1::HostMessage = STEEL_CODEC.read_json(&mut input).unwrap();
    let v1::HostMessage::HostReply(reply) = STEEL_CODEC.read_json(&mut input).unwrap() else {
        panic!()
    };
    assert_eq!((reply.exchange_id, reply.next_id), (2, 3));
    assert!(reply.reply.unwrap_err().contains("unavailable"));
    assert!(input.is_empty());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod manifest_runner_describe_tests {
    use super::*;
    use crate::runner_client::{Client, CommandLaunch, Payload};

    fn peer(mode: &str) -> (tempfile::TempDir, Client) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let program = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
        let mut client = Client::command(
            CommandLaunch {
                program: Path::new(&program),
                args: &[mode.into(), "wire".into()],
                root: &root,
                label: "exec",
                id: "1".into(),
                overlay: Default::default(),
                inherited: Default::default(),
            },
            Default::default(),
            |_, _, _| panic!("discovery dispatched a callback"),
            |_| Ok(()),
        )
        .unwrap();
        client
            .group()
            .initialize(
                Initialization {
                    plugin: v1::Plugin {
                        id: 1,
                        generation: 7,
                        location: super::super::super::tests::file_params(root.join("plugin.kdl"))
                            .location,
                    },
                    role: v1::Role::Parent,
                    server: v1::ServerMetadata {
                        binary: "yinz".into(),
                        session: None,
                        incarnation: None,
                    },
                },
                Payload {
                    root,
                    entry: None,
                    runner: Value::Null,
                },
            )
            .unwrap()
            .result
            .unwrap();
        (dir, client)
    }

    #[test]
    fn manifest_worker_status() {
        let (_dir, client) = peer("manifest-names");
        client.check_running().unwrap();
        client.interruption_handle().interrupt();
        assert!(client.check_running().is_err());
    }

    #[test]
    fn manifest_runner_describe_names() {
        let (dir, mut client) = peer("manifest-names-invalid");
        std::fs::write(dir.path().join("names.json"), r#"["first","first"]"#).unwrap();
        let pid = client.test_runtime().process_id();
        let outcome = client.group().describe_names().unwrap();
        assert!(outcome
            .result
            .unwrap_err()
            .to_string()
            .contains("duplicate"));
        assert_eq!(outcome.output, "roster display");
        assert_eq!(outcome.logs, "roster diagnostic");
        reaped(pid);
        assert!(client.group().describe_names().is_err());
        for (mode, cause) in [
            ("manifest-names-host", "forbidden HostCall"),
            ("manifest-names-pane", "unexpected runner result"),
        ] {
            let (_dir, mut client) = peer(mode);
            let pid = client.test_runtime().process_id();
            let error = client.group().describe_names().unwrap_err();
            assert!(format!("{error:#}").contains(cause), "{error:#}");
            reaped(pid);
        }
        let (_dir, mut client) = peer("manifest-names");
        assert!(client.group().describe(json!({})).is_err());
        assert!(client
            .group()
            .describe_names()
            .unwrap()
            .result
            .unwrap()
            .is_empty());
        let (_dir, mut client) = peer("manifest-describe");
        assert!(client.group().describe_names().is_err());
        assert!(client.group().describe(json!({})).unwrap().result.unwrap());
    }

    #[test]
    fn runner_status_early_exit_and_rejection() {
        for (mode, selection, suffix) in [
            (
                "manifest-early-exit",
                "runner unknown unknown selected protocol unknown",
                "EARLY_EXIT_SUFFIX",
            ),
            (
                "manifest-reject",
                "runner script 2 selected protocol 42",
                "READY_STDERR_SUFFIX",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let program = std::env::var_os("YINZ_TEST_V1_RUNNER").unwrap();
            let captured = Arc::new(Mutex::new(Vec::new()));
            let sink = captured.clone();
            let error = Client::command(
                CommandLaunch {
                    program: Path::new(&program),
                    args: &[mode.into()],
                    root: &root,
                    label: "example",
                    id: "1".into(),
                    overlay: Default::default(),
                    inherited: Default::default(),
                },
                Default::default(),
                |_, _, _| panic!(),
                move |bytes| {
                    sink.lock().unwrap().extend_from_slice(bytes);
                    Ok(())
                },
            )
            .err()
            .unwrap();
            let message = format!("{error:#}");
            assert!(
                message.contains(selection) && message.contains("offers protocol [1]"),
                "{message}"
            );
            if mode == "manifest-early-exit" {
                assert_eq!(message.matches("exit status: 25").count(), 1, "{message}");
            }
            assert_eq!(message.matches(suffix).count(), 1, "{message}");
            assert_eq!(
                String::from_utf8_lossy(&captured.lock().unwrap())
                    .matches(suffix)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn manifest_runner_describe_frame_fit_and_unsent_over() {
        let (_dir, mut client) = peer("manifest-describe");
        let call = |configuration| {
            v1::HostMessage::Call(v1::Call {
                exchange_id: 3,
                generation: 7,
                group: v1::Group::Start,
                entry: v1::Entry::Enter,
                actor: None,
                operation: v1::Operation::Describe(v1::Configuration { configuration }),
            })
        };
        let base = v1::measure(&call(json!({"x":""}))).unwrap();
        let trace = record_wire(client.test_runtime());
        for extra in [1, 0] {
            let cfg = json!({"x":escaped_value(PAYLOAD_CAP+extra,&" ".repeat(base))});
            assert_eq!(
                v1::measure(&call(cfg.clone())).unwrap(),
                PAYLOAD_CAP + extra
            );
            let result = client.group().describe(cfg);
            if extra == 1 {
                assert!(format!("{:#}", result.unwrap_err()).contains("96 MiB"));
                assert!(trace.lock().unwrap()[1].is_empty());
            } else {
                assert!(result.unwrap().result.unwrap());
                assert_eq!(trace.lock().unwrap()[1].len(), 4 + PAYLOAD_CAP);
            }
        }
    }

    #[test]
    fn manifest_runner_describe_retirement() {
        for (mode, cause) in [
            ("manifest-describe-host", "forbidden HostCall"),
            (
                "manifest-describe-size",
                "frame payload exceeds 100663296 bytes",
            ),
            ("manifest-describe-bad", "boolean"),
            ("manifest-describe-object", "boolean"),
            ("manifest-describe", "exited"),
        ] {
            let (_dir, mut client) = peer(mode);
            let pid = client.test_runtime().process_id();
            let trace = record_wire(client.test_runtime());
            if cause == "exited" {
                client.interruption_handle().interrupt();
            }
            let error = client.group().describe(json!({})).unwrap_err();
            assert!(format!("{error:#}").contains(cause), "{error:#}");
            let sent = trace.lock().unwrap()[1].len();
            assert_eq!(sent == 0, cause == "exited");
            assert!(client.interruption_handle().process_stopped());
            reaped(pid);
            assert!(client.group().describe(json!({})).is_err());
            assert_eq!(trace.lock().unwrap()[1].len(), sent);
        }
    }

    #[test]
    fn manifest_runner_describe_absolute_deadline() {
        use Observation::*;
        for (stage, names) in ["encoded", "send", "receive", "inside"]
            .into_iter()
            .flat_map(|stage| [(stage, true), (stage, false)])
        {
            let (_dir, mut client) = peer("manifest-describe-names");
            let pid = client.test_runtime().process_id();
            let start = Instant::now();
            let deadline = start + DEADLINE;
            let clock = Arc::new(Mutex::new((start, false)));
            let observed = clock.clone();
            client.test_runtime().observe(move |event| {
                let mut state = observed.lock().unwrap();
                match event {
                    Encoded => {
                        state.0 = if stage == "encoded" {
                            deadline
                        } else {
                            start + Duration::from_secs(7)
                        }
                    },
                    Send(d) => {
                        assert_eq!(d, deadline);
                        if stage == "send" {
                            state.0 = deadline;
                        }
                    },
                    Receive(d) => {
                        assert_eq!(d, deadline);
                        state.0 = if stage == "receive" {
                            deadline
                        } else {
                            deadline - Duration::from_nanos(1)
                        };
                    },
                    Validated => state.1 = true,
                    _ => {},
                }
                state.0
            });
            let result = if names {
                client
                    .group()
                    .describe_names()
                    .map(|outcome| outcome.result.unwrap().is_empty())
            } else {
                client
                    .group()
                    .describe(json!({}))
                    .map(|outcome| outcome.result.unwrap())
            };
            assert_eq!(
                clock.lock().unwrap().1,
                stage == "inside",
                "{stage}: {result:?}"
            );
            if stage == "inside" {
                assert!(result.unwrap());
            } else {
                assert!(format!("{:#}", result.unwrap_err()).contains("deadline"));
                assert!(client.interruption_handle().process_stopped());
                reaped(pid);
                assert!(client.group().describe(json!({})).is_err());
            }
        }
    }
}
