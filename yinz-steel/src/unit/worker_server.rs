use super::*;
use crate::worker::protocol::tests::{
    assert_reserve, capacity_overflow, legacy_frame, StreamFault,
};
use serde_json::json;
use std::{
    collections::{TryReserveError, VecDeque},
    io::Cursor,
};
use yinz_plugin_protocol::frame::FrameCodec;

const READY: &str = r#"{"Finished":{"result":{"Ok":"Ready"},"output":"","logs":""}}"#;
const FALLBACK: &str = r#"{"Finished":{"result":{"Err":"result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB"},"output":"","logs":""}}"#;
pub(in crate::worker) const RENDER_SETUP: &str = r#"(define renders 0)
    (define (render rows columns)
      (set! renders (+ renders 1))
      (make-string 16777216 (integer->char 0)))"#;

#[derive(Debug)]
enum Step {
    Input {
        phase: Phase,
        bytes: Cursor<Vec<u8>>,
        fault: Option<StreamFault>,
    },
    Output {
        phase: Phase,
        bytes: Vec<u8>,
        received: Vec<u8>,
        fault: Option<StreamFault>,
    },
    End,
}

fn input(phase: Phase, bytes: Vec<u8>) -> Step {
    Step::Input {
        phase,
        bytes: Cursor::new(bytes),
        fault: None,
    }
}

fn output(phase: Phase, payload: &str) -> Step {
    output_fault(phase, payload, None)
}

fn output_fault(phase: Phase, payload: &str, fault: impl Into<Option<StreamFault>>) -> Step {
    Step::Output {
        phase,
        bytes: legacy_frame(payload),
        received: Vec::new(),
        fault: fault.into(),
    }
}

fn call(payload: &str) -> Step {
    input(Phase::Call, legacy_frame(payload))
}

fn eval(source: &str) -> Step {
    call(&json!({"Call":{"Eval":{"source":source,"path":null,"root":null}}}).to_string())
}

fn eval_result(value: &str) -> Step {
    output(
        Phase::Finished,
        &format!(
            r#"{{"Finished":{{"result":{{"Ok":{{"Eval":[{}]}}}},"output":"","logs":""}}}}"#,
            json!(value)
        ),
    )
}

#[derive(Debug, PartialEq, Eq)]
enum Execution {
    Eval(Vec<String>, String),
    Error(String),
    Text(usize),
}

#[derive(Clone)]
struct Fixture(Arc<Mutex<Script>>);

struct Script {
    worker_setup: Option<String>,
    drain_fault: (bool, bool),
    entries: Vec<(String, String, String)>,
    staged: Vec<String>,
    steps: VecDeque<Step>,
    phase: Phase,
    phases: Vec<Phase>,
    reads: Vec<(Phase, usize, usize)>,
    writes: Vec<(Phase, usize)>,
    flushes: Vec<Phase>,
    reserve_fault: Option<Phase>,
    later_growth: bool,
    publication: Option<(String, bool)>,
    events: Vec<&'static str>,
    reserve_hits: Vec<(Phase, usize)>,
    reply_reservations: Vec<usize>,
    logical_limit: usize,
    cap_request: bool,
    cap_finished: bool,
    caps: Vec<(Phase, usize)>,
    verify_callback_stream: Option<StreamFault>,
    verify_callback_decode: bool,
    callback_errors: Vec<String>,
    executions: Vec<Execution>,
    finished: Vec<std::result::Result<Output, FinishedError>>,
}

impl Fixture {
    fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self(Arc::new(Mutex::new(Script {
            worker_setup: None,
            drain_fault: (false, false),
            entries: vec![],
            staged: vec![],
            steps: steps.into_iter().collect(),
            phase: Phase::Ready,
            phases: Vec::new(),
            reads: Vec::new(),
            writes: Vec::new(),
            flushes: Vec::new(),
            reserve_fault: None,
            later_growth: false,
            publication: None,
            events: Vec::new(),
            reserve_hits: Vec::new(),
            reply_reservations: Vec::new(),
            logical_limit: crate::worker::MAX_FRAME,
            cap_request: false,
            cap_finished: false,
            caps: Vec::new(),
            verify_callback_stream: None,
            verify_callback_decode: false,
            callback_errors: Vec::new(),
            executions: Vec::new(),
            finished: Vec::new(),
        })))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Script> {
        self.0.lock().unwrap()
    }

    fn run(&self) -> anyhow::Error {
        run(self.clone()).unwrap_err()
    }

    fn complete(&self) {
        let error = self.run();
        assert_eq!(error.to_string(), "read Steel worker frame length");
        let io = error.downcast_ref::<io::Error>().unwrap();
        assert_eq!(io.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(io.to_string(), "end of child fixture");
        assert!(matches!(self.lock().steps.as_slices(), ([Step::End], [])));
    }
}

impl Script {
    fn assert_finished_eval(&self, index: usize, value: &str) {
        let Ok(Output::Eval(eval)) = &self.finished[index] else {
            panic!("Finished {index} did not contain a successful Eval");
        };
        assert_eq!(eval.values, [value]);
        assert!(eval.output.is_empty());
    }
}

impl FrameIo for Fixture {
    fn input(&self) -> impl Read + '_ {
        self
    }
    fn output(&self) -> impl Write + '_ {
        self
    }

    fn setup(&self, runtime: &mut Runtime) {
        if let Some(source) = self.lock().worker_setup.clone() {
            runtime.eval(&source).unwrap();
        }
    }

    fn entry_drain(&self, display: &mut Result<String>, logs: &mut Result<Logs>) {
        let (d, l) = std::mem::take(&mut self.lock().drain_fault);
        if d {
            *display = Err(anyhow!("display read"));
        }
        if l {
            *logs = Err(anyhow!("log read"));
        }
    }
    fn callback_limit(&self) -> usize {
        self.lock().logical_limit
    }

    fn entering(&self, _: &Response) {
        self.lock().events.push("enter");
    }

    fn publish(&self, bytes: &[u8]) -> bool {
        let mut script = self.lock();
        let (record, success) = script.publication.take().expect("unexpected publication");
        assert_eq!(bytes, record.as_bytes());
        script
            .events
            .push(if success { "published" } else { "failed" });
        success
    }

    fn provisional(&self, pending: bool) {
        self.lock()
            .events
            .push(if pending { "suppressed" } else { "provisional" });
    }

    fn codec(&self, phase: Phase) -> FrameCodec {
        let mut script = self.lock();
        script.phase = phase;
        script.phases.push(phase);
        if (phase == Phase::CallbackRequest && std::mem::take(&mut script.cap_request))
            || (phase == Phase::Finished && script.cap_finished)
        {
            return FrameCodec::new(1);
        }
        super::super::protocol::STEEL_CODEC
    }

    fn reserve(
        &self,
        phase: Phase,
        bytes: &mut Vec<u8>,
        size: usize,
    ) -> std::result::Result<(), TryReserveError> {
        let mut script = self.lock();
        if phase == Phase::CallbackReply {
            script.reply_reservations.push(size);
        }
        if script.reserve_fault == Some(phase) && (!script.later_growth || !bytes.is_empty()) {
            script.reserve_fault = None;
            script.reserve_hits.push((phase, size));
            return Err(capacity_overflow());
        }
        drop(script);
        bytes.try_reserve_exact(size)
    }

    fn frame_failed(&self, phase: Phase, error: &FrameError) {
        if let FrameError::PayloadTooLarge { max_payload_len } = error {
            self.lock().caps.push((phase, *max_payload_len));
        }
    }

    fn staging(&self, phase: Phase, response: &impl serde::Serialize) {
        if self.lock().worker_setup.is_some() {
            self.lock()
                .staged
                .push(serde_json::to_string(response).unwrap());
        }
        if phase == Phase::Fallback {
            let script = self.lock();
            if script.cap_finished {
                assert_eq!(script.caps, [(Phase::Finished, 1)]);
                assert!(script.executions.is_empty());
            } else {
                assert_eq!(script.caps, [(Phase::Finished, 100_663_296)]);
                assert_eq!(script.executions.last(), Some(&Execution::Text(16_777_216)));
            }
            let expected = if matches!(script.steps.front(),Some(Step::Output { bytes,.. }) if bytes.is_empty())
            {
                FALLBACK.replace("\"Err\"", "\"Ent\"")
            } else {
                FALLBACK.into()
            };
            assert_eq!(serde_json::to_string(response).unwrap(), expected);
        }
    }

    fn callback_failed(&self, error: &anyhow::Error) {
        let mut script = self.lock();
        if let Some(fault) = script.verify_callback_stream {
            fault.assert_cause(error, stream_context(fault));
        }
        if script.verify_callback_decode {
            let cause = error.downcast_ref::<serde_json::Error>().unwrap();
            assert_eq!(cause.classify(), serde_json::error::Category::Syntax);
            assert_eq!(cause.to_string(), "expected value at line 1 column 1");
        }
        script.callback_errors.push(format!("{error:#}"));
    }

    fn executed(&self, result: &Result<Output>) {
        let observed = match result {
            Ok(Output::Eval(eval)) => Execution::Eval(eval.values.clone(), eval.output.clone()),
            Ok(Output::RenderBeforeLoad(text) | Output::RenderLoaded(text)) => {
                Execution::Text(text.len())
            },
            Err(error) => Execution::Error(format!("{error:#}")),
            _ => return,
        };
        let mut script = self.lock();
        script.events.push("executed");
        script.executions.push(observed);
    }
}

impl Read for &Fixture {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut script = self.lock();
        let phase = script.phase;
        match script
            .steps
            .front_mut()
            .expect("unexpected read after script")
        {
            Step::End => {
                assert_eq!(phase, Phase::Call);
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "end of child fixture",
                ))
            },
            Step::Input {
                phase: expected,
                bytes,
                fault,
            } => {
                assert_eq!(phase, *expected, "read before expected exchange");
                let at_header = bytes.position() < 4;
                if let Some(fault) = fault
                    && at_header == (*fault == StreamFault::Header)
                {
                    let error = fault.error();
                    script.steps.pop_front();
                    script.reads.push((phase, buffer.len(), 0));
                    return Err(error);
                }
                let count = bytes.read(buffer)?;
                if bytes.position() as usize == bytes.get_ref().len() {
                    script.steps.pop_front();
                }
                script.reads.push((phase, buffer.len(), count));
                Ok(count)
            },
            step => panic!("unexpected {phase:?} read before {step:?}"),
        }
    }
}

impl Write for &Fixture {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut script = self.lock();
        let phase = script.phase;
        let Some(Step::Output {
            phase: expected,
            bytes,
            received,
            fault,
        }) = script.steps.front_mut()
        else {
            panic!(
                "unexpected {phase:?} write before {:?}",
                script.steps.front()
            );
        };
        assert_eq!(phase, *expected);
        if *fault == Some(StreamFault::Write) && !received.is_empty() {
            script.steps.pop_front();
            script.writes.push((phase, 0));
            return Err(StreamFault::Write.error());
        }
        let count = if *fault == Some(StreamFault::Write) {
            7
        } else {
            buffer.len()
        };
        if !bytes.is_empty() {
            assert_eq!(
                &buffer[..count],
                &bytes[received.len()..received.len() + count]
            );
        }
        received.extend_from_slice(&buffer[..count]);
        script.writes.push((phase, count));
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut script = self.lock();
        let phase = script.phase;
        let Some(Step::Output {
            phase: expected,
            bytes,
            received,
            fault,
        }) = script.steps.pop_front()
        else {
            panic!("unexpected {phase:?} flush");
        };
        assert_eq!(phase, expected);
        if bytes.is_empty() {
            let Response::Finished(Finished {
                result: Arm::Ent(message),
                output: protocol::Field::Plain(display),
                logs: Logs::Plain(logs),
            }) = protocol::STEEL_CODEC
                .read_json(&mut received.as_slice())
                .unwrap()
            else {
                panic!("missing entry failure")
            };
            script.entries.push((message, display, logs));
            script.flushes.push(phase);
            return Ok(());
        }
        assert_eq!(received, bytes);
        script.flushes.push(phase);
        if fault == Some(StreamFault::Flush) {
            return Err(StreamFault::Flush.error());
        }
        if matches!(phase, Phase::Finished | Phase::Fallback) {
            let Response::Finished(result) = super::super::protocol::STEEL_CODEC
                .read_json(&mut received.as_slice())
                .unwrap()
            else {
                panic!("expected Finished frame");
            };
            script.finished.push(match result.result {
                Arm::Ok(v) => Ok(v),
                Arm::Err(e) => Err(e),
                _ => panic!("unexpected result"),
            });
        }
        Ok(())
    }
}

fn ready() -> Step {
    output(Phase::Ready, READY)
}

fn stream_context(fault: StreamFault) -> &'static str {
    match fault {
        StreamFault::Header => "read Steel worker frame length",
        StreamFault::Body => "read Steel worker frame",
        StreamFault::Write => "write Steel worker frame",
        StreamFault::Flush => "flush Steel worker frame",
    }
}

fn assert_unread_call(script: &Script) {
    assert!(
        matches!(script.steps.front(), Some(Step::Input { phase: Phase::Call, bytes, .. }) if bytes.position() == 0)
    );
}

#[test]
fn ready_write_and_call_read_preserve_original_frame_errors() {
    let fixture = Fixture::new([eval("42")]);
    fixture.lock().reserve_fault = Some(Phase::Ready);
    assert_reserve(&fixture.run(), Phase::Ready);
    {
        let script = fixture.lock();
        assert_eq!(script.phases, [Phase::Ready]);
        assert_eq!(script.reserve_hits, [(Phase::Ready, 4)]);
        assert!(script.writes.is_empty() && script.flushes.is_empty() && script.reads.is_empty());
        assert_unread_call(&script);
    }
    for fault in [StreamFault::Write, StreamFault::Flush] {
        let fixture = Fixture::new([output_fault(Phase::Ready, READY, fault), eval("42")]);
        fault.assert_cause(&fixture.run(), stream_context(fault));
        let script = fixture.lock();
        assert_eq!(script.phases, [Phase::Ready]);
        assert_eq!(
            script.flushes.len(),
            usize::from(fault == StreamFault::Flush)
        );
        assert!(script.reads.is_empty());
        assert_unread_call(&script);
    }
    for fault in [StreamFault::Header, StreamFault::Body] {
        let fixture = Fixture::new([
            ready(),
            Step::Input {
                phase: Phase::Call,
                bytes: Cursor::new(legacy_frame(r#"{"Call":"Tick"}"#)),
                fault: Some(fault),
            },
            eval("42"),
        ]);
        fault.assert_cause(&fixture.run(), stream_context(fault));
        let script = fixture.lock();
        assert_eq!(script.phases, [Phase::Ready, Phase::Call]);
        assert_eq!(
            script.reads.len(),
            if fault == StreamFault::Header { 1 } else { 2 }
        );
        assert_eq!(script.flushes, [Phase::Ready]);
        assert_unread_call(&script);
    }
    let fixture = Fixture::new([ready(), input(Phase::Call, legacy_frame("]")), eval("42")]);
    let error = fixture.run();
    assert_eq!(error.to_string(), "decode Steel worker frame");
    assert_eq!(
        error
            .downcast_ref::<serde_json::Error>()
            .unwrap()
            .classify(),
        serde_json::error::Category::Syntax
    );
    assert_unread_call(&fixture.lock());

    let fixture = Fixture::new([ready(), call(r#"{"Call":"Tick"}"#)]);
    fixture.lock().reserve_fault = Some(Phase::Call);
    assert_reserve(&fixture.run(), Phase::Call);
    let script = fixture.lock();
    assert_eq!(script.reserve_hits, [(Phase::Call, 15)]);
    assert_eq!(script.reads, [(Phase::Call, 4, 4)]);
    assert!(
        matches!(script.steps.front(), Some(Step::Input { bytes, .. }) if bytes.position() == 4)
    );
    assert_eq!(script.flushes, [Phase::Ready]);
}

const EXPRESSION: &str = r#"(yinz-command "probe")"#;
const REQUEST: &str = r#"{"HostCall":"probe"}"#;
const REPLY: &str = r#"{"HostReply":{"Ok":"host success"}}"#;
const SUCCESS: &str = "\"host success\"";

fn caught(after: &str) -> Step {
    eval(&format!(
        "(with-handler (lambda (error) (error-object-message error)) {EXPRESSION}) {after}"
    ))
}

fn failure(message: &str) -> Step {
    eval_result(&format!("\"{message}\""))
}

fn assert_finished_error(script: &Script, message: &str) {
    script.assert_finished_eval(0, &format!("\"{message}\""));
}

fn recovery() -> [Step; 4] {
    // The second call is read only after the first Finished flushes.
    [
        eval(EXPRESSION),
        output(Phase::CallbackRequest, REQUEST),
        input(Phase::CallbackReply, legacy_frame(REPLY)),
        eval_result(SUCCESS),
    ]
}

fn callback_reserve(phase: Phase) {
    callback_fault(phase, false, true);
    if phase == Phase::CallbackRequest {
        callback_fault(phase, true, true);
    }
}

#[test]
fn callback_encode_reserve_publication_failure() {
    callback_fault(Phase::CallbackRequest, true, false);
}

fn callback_fault(phase: Phase, later: bool, success: bool) {
    let expected = if phase == Phase::CallbackReply {
        "reserve Steel worker frame payload buffer"
    } else {
        "reserve Steel worker frame encoding buffer"
    };
    let after = r#"(with-handler (lambda (error) (error-object-message error)) (yinz-command "never sent"))"#;
    let mut steps = vec![ready(), caught(after)];
    if phase == Phase::CallbackReply {
        steps.push(output(Phase::CallbackRequest, REQUEST));
        steps.push(input(Phase::CallbackReply, legacy_frame(REPLY)));
    }
    steps.push(eval("99"));
    let fixture = Fixture::new(steps);
    fixture.lock().reserve_fault = Some(phase);
    fixture.lock().later_growth = later;
    let mut events = vec!["enter"];
    if phase == Phase::CallbackRequest {
        let record = format!(
            "\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError {}\x1f\n",
            capacity_overflow()
        );
        fixture.lock().publication = Some((record, success));
        events.push(if success { "published" } else { "failed" });
    }
    events.push("provisional");
    events.extend(["enter", "suppressed"]);
    events.push("executed");
    assert_reserve(&fixture.run(), phase);
    let script = fixture.lock();
    assert_eq!(script.events, events);
    assert!(script.publication.is_none());
    if phase == Phase::CallbackReply {
        assert_eq!(script.reserve_hits, [(phase, REPLY.len())]);
        assert_eq!(script.reply_reservations, [REPLY.len()]);
        assert_eq!(
            script
                .reads
                .iter()
                .filter(|(phase, _, _)| *phase == Phase::CallbackReply)
                .copied()
                .collect::<Vec<_>>(),
            [(Phase::CallbackReply, 4, 4)]
        );
        assert_eq!(script.flushes, [Phase::Ready, Phase::CallbackRequest]);
        assert!(
            matches!(script.steps.front(), Some(Step::Input { bytes, .. }) if bytes.position() == 4)
        );
        assert!(
            matches!(script.steps.get(1), Some(Step::Input { phase: Phase::Call, bytes, .. }) if bytes.position() == 0)
        );
    } else {
        assert_eq!(script.reserve_hits.len(), 1);
        assert_eq!(script.reserve_hits[0].0, phase);
        if !later {
            assert_eq!(script.reserve_hits[0].1, 4);
        }
        assert_eq!(script.flushes, [Phase::Ready]);
        assert!(script
            .writes
            .iter()
            .all(|(phase, _)| *phase == Phase::Ready));
        assert!(script
            .reads
            .iter()
            .all(|(phase, _, _)| *phase == Phase::Call));
        assert_unread_call(&script);
    }
    let expected_phases = if phase == Phase::CallbackReply {
        &[
            Phase::Ready,
            Phase::Call,
            Phase::CallbackRequest,
            Phase::CallbackReply,
        ][..]
    } else {
        &[Phase::Ready, Phase::Call, Phase::CallbackRequest][..]
    };
    assert_eq!(script.phases, expected_phases);
    let execution = Execution::Eval(vec![format!("\"{expected}\""); 2], String::new());
    assert_eq!(script.executions, [execution]);
}

#[test]
fn host_reply_read_reservation_failure_exits_worker_loop() {
    callback_reserve(Phase::CallbackReply);
}
#[test]
fn host_call_staging_reservation_failure_exits_worker_loop() {
    callback_reserve(Phase::CallbackRequest);
}

fn unexpected_reply(reply: &str, diagnostic: &str) {
    let fixture = Fixture::new(
        [
            ready(),
            caught(""),
            output(Phase::CallbackRequest, REQUEST),
            input(Phase::CallbackReply, legacy_frame(reply)),
            failure(diagnostic),
        ]
        .into_iter()
        .chain(recovery())
        .chain([Step::End]),
    );
    fixture.complete();
    let script = fixture.lock();
    assert_finished_error(&script, diagnostic);
    script.assert_finished_eval(1, SUCCESS);
    assert_eq!(
        script.flushes,
        [
            Phase::Ready,
            Phase::CallbackRequest,
            Phase::Finished,
            Phase::CallbackRequest,
            Phase::Finished
        ]
    );
}

#[test]
fn host_callback_rejects_unexpected_reply_and_keeps_worker_loop() {
    unexpected_reply(r#"{"Call":"Tick"}"#, "expected Steel host reply");
}

#[test]
fn callback_request_cap_preserves_legacy_wire_and_worker_loop() {
    let mut steps = vec![ready()];
    let caught = format!(
        "(define cap-message (with-handler (lambda (error) (error-object-message error)) {}))
                 (if (equal? cap-message \"serialize Steel worker frame\") {} (error cap-message))",
        EXPRESSION, EXPRESSION
    );
    steps.extend([
        eval(&caught),
        output(Phase::CallbackRequest, REQUEST),
        input(Phase::CallbackReply, legacy_frame(REPLY)),
        eval_result(SUCCESS),
        eval("123"),
        eval_result("123"),
    ]);
    steps.push(Step::End);
    let fixture = Fixture::new(steps);
    fixture.lock().cap_request = true;
    fixture.complete();
    let script = fixture.lock();
    script.assert_finished_eval(0, SUCCESS);
    script.assert_finished_eval(1, "123");
    assert_eq!(script.caps, [(Phase::CallbackRequest, 1)]);
    assert_eq!(
        script.callback_errors,
        ["serialize Steel worker frame: Steel worker frame exceeds 96 MiB"]
    );
    assert_eq!(script.reply_reservations, [REPLY.len()]);
    assert_eq!(
        script
            .flushes
            .iter()
            .filter(|phase| **phase == Phase::CallbackRequest)
            .count(),
        1
    );
}

fn callback_reply_cap() {
    let fixture = Fixture::new([
        ready(),
        caught(""),
        output(Phase::CallbackRequest, REQUEST),
        input(Phase::CallbackReply, vec![0x06, 0, 0, 1]),
        failure("Steel worker frame exceeds 96 MiB"),
        Step::End,
    ]);
    fixture.complete();
    let script = fixture.lock();
    assert_finished_error(&script, "Steel worker frame exceeds 96 MiB");
    assert_eq!(script.caps, [(Phase::CallbackReply, 100_663_296)]);
    assert_eq!(
        script.callback_errors,
        ["Steel worker frame exceeds 96 MiB"]
    );
    assert_eq!(
        script.flushes,
        [Phase::Ready, Phase::CallbackRequest, Phase::Finished]
    );
    assert!(script.reply_reservations.is_empty());
    assert_eq!(
        script
            .reads
            .iter()
            .filter(|(phase, _, _)| *phase == Phase::CallbackReply)
            .copied()
            .collect::<Vec<_>>(),
        [(Phase::CallbackReply, 4, 4)]
    );
}

#[test]
fn host_reply_cap_header_preserves_legacy_diagnostic() {
    callback_reply_cap();
}

#[test]
fn callback_stream_stages_preserve_context_and_original_causes() {
    for fault in [
        Some(StreamFault::Header),
        Some(StreamFault::Body),
        None,
        Some(StreamFault::Write),
        Some(StreamFault::Flush),
    ] {
        let context = fault.map_or("decode Steel worker frame", stream_context);
        let stream_fault =
            fault.filter(|fault| matches!(fault, StreamFault::Write | StreamFault::Flush));
        let detail = fault.map_or_else(
            || "expected value at line 1 column 1".into(),
            |fault| fault.to_string(),
        );
        let mapped = format!("{context}: {detail}");
        let displayed = context;
        let mut steps = vec![
            ready(),
            caught(""),
            output_fault(Phase::CallbackRequest, REQUEST, stream_fault),
        ];
        if stream_fault.is_none() {
            let bytes = legacy_frame(if fault.is_none() { "]" } else { REPLY });
            steps.push(Step::Input {
                phase: Phase::CallbackReply,
                bytes: Cursor::new(bytes),
                fault,
            });
        }
        steps.push(failure(displayed));
        if fault.is_none() {
            steps.extend(recovery());
        }
        steps.push(Step::End);
        let fixture = Fixture::new(steps);
        fixture.lock().verify_callback_stream = fault;
        fixture.lock().verify_callback_decode = fault.is_none();
        fixture.complete();
        let script = fixture.lock();
        assert_eq!(script.callback_errors, [mapped], "{fault:?}");
        assert_eq!(
            script
                .reads
                .iter()
                .filter(|(phase, _, _)| *phase == Phase::CallbackReply)
                .count(),
            match fault {
                Some(StreamFault::Header) => 1,
                Some(StreamFault::Body) => 2,
                None => 4,
                _ => 0,
            }
        );
    }
}

fn finished_stream_fault(fault: StreamFault) {
    let fixture = Fixture::new([
        ready(),
        eval("42"),
        output_fault(
            Phase::Finished,
            r#"{"Finished":{"result":{"Ok":{"Eval":["42"]}},"output":"","logs":""}}"#,
            fault,
        ),
        eval("99"),
    ]);
    let context = match fault {
        StreamFault::Write => "write Steel worker response",
        StreamFault::Flush => "flush Steel worker response",
        _ => unreachable!(),
    };
    fault.assert_cause(&fixture.run(), context);
    let script = fixture.lock();
    assert_eq!(script.phases, [Phase::Ready, Phase::Call, Phase::Finished]);
    assert_eq!(
        script.flushes.contains(&Phase::Finished),
        fault == StreamFault::Flush
    );
    assert_unread_call(&script);
}

#[test]
fn finished_write_preserves_context_and_io_cause() {
    finished_stream_fault(StreamFault::Write);
}
#[test]
fn finished_flush_preserves_context_and_io_cause() {
    finished_stream_fault(StreamFault::Flush);
}

#[test]
fn finished_reservation_failure_exits_worker_loop_without_writing() {
    // A setup error follows the same staged Finished and overflow paths.
    for capped in [false, true] {
        let request = call(
            &json!({"Call":{"Eval":{"source":"(yinz-command 42)","path":null,
            "root":{"entry":"bad.txt","repository_root":null,"location":{"File":"bad.txt"}}}}})
            .to_string(),
        );
        let error = r#"{"Finished":{"result":{"Err":{"setup":"module path needs an explicit .scm, .ss or .sld extension","causes":[]}},"output":"","logs":""}}"#;
        let phase = if capped {
            Phase::Fallback
        } else {
            Phase::Finished
        };
        let fixture = Fixture::new([
            ready(),
            request,
            output(phase, if capped { FALLBACK } else { error }),
            Step::End,
        ]);
        fixture.lock().cap_finished = capped;
        fixture.complete();
        let script = fixture.lock();
        assert_eq!(script.flushes, [Phase::Ready, phase]);
        assert!(script.executions.is_empty());
        assert!(matches!(script.finished.as_slice(), [Err(_)]));
    }

    let fixture = Fixture::new([ready(), eval("42"), eval("99")]);
    fixture.lock().reserve_fault = Some(Phase::Finished);
    assert_reserve(&fixture.run(), Phase::Finished);
    let script = fixture.lock();
    assert_eq!(
        script.executions,
        [Execution::Eval(vec!["42".into()], String::new())]
    );
    assert_eq!(script.phases, [Phase::Ready, Phase::Call, Phase::Finished]);
    assert_eq!(script.reserve_hits, [(Phase::Finished, 4)]);
    assert_eq!(script.flushes, [Phase::Ready]);
    assert!(script
        .writes
        .iter()
        .all(|(phase, _)| *phase == Phase::Ready));
    assert_unread_call(&script);
}

#[test]
fn finished_fallback_failures_exit_worker_loop() {
    for fault in [None, Some(StreamFault::Write), Some(StreamFault::Flush)] {
        let mut steps = vec![
            ready(),
            eval(RENDER_SETUP),
            output(
                Phase::Finished,
                r#"{"Finished":{"result":{"Ok":{"Eval":[]}},"output":"","logs":""}}"#,
            ),
            call(r#"{"Call":{"Render":[24,80]}}"#),
        ];
        if let Some(fault) = fault {
            steps.push(output_fault(Phase::Fallback, FALLBACK, fault));
        }
        steps.push(eval("99"));
        let fixture = Fixture::new(steps);
        if fault.is_none() {
            fixture.lock().reserve_fault = Some(Phase::Fallback);
        }
        let error = fixture.run();
        let script = fixture.lock();
        assert_eq!(script.caps, [(Phase::Finished, 100_663_296)]);
        assert_eq!(
            script.phases,
            [
                Phase::Ready,
                Phase::Call,
                Phase::Finished,
                Phase::Call,
                Phase::Finished,
                Phase::Fallback
            ]
        );
        let fallback_writes: Vec<_> = script
            .writes
            .iter()
            .filter_map(|(phase, count)| (*phase == Phase::Fallback).then_some(*count))
            .collect();
        match fault {
            None => {
                assert_reserve(&error, Phase::Fallback);
                assert_eq!(script.reserve_hits, [(Phase::Fallback, 4)]);
                assert!(fallback_writes.is_empty());
            },
            Some(fault) => {
                assert!(script.reserve_hits.is_empty());
                if fault == StreamFault::Write {
                    fault.assert_cause(&error, "write Steel worker response");
                    assert_eq!(fallback_writes, [7, 0]);
                } else {
                    fault.assert_cause(&error, "flush Steel worker response");
                    assert_eq!(fallback_writes, [FALLBACK.len() + 4]);
                }
            },
        }
        assert_eq!(
            script.flushes.contains(&Phase::Fallback),
            fault == Some(StreamFault::Flush)
        );
        assert_unread_call(&script);
    }
}

#[test]
fn invalid_continuations_and_failed_drains() {
    for payload in [r#"{"Next":"Unload"}"#, r#"{"HostReply":{"Ok":null}}"#] {
        let fixture = Fixture::new([output(Phase::Ready, READY), call(payload)]);
        assert_eq!(fixture.run().to_string(), "unexpected Steel host reply");
    }
    let fixture = Fixture::new([
        output(Phase::Ready, READY),
        eval("42"),
        eval_result("42"),
        call(r#"{"HostReply":{"Ok":null}}"#),
    ]);
    assert_eq!(fixture.run().to_string(), "unexpected Steel host reply");

    for primary in [true, false] {
        for logs in [true, false] {
            let runtime = Runtime::new(|_, _, command| Ok(command)).unwrap();
            let (broken, mut good) = if logs {
                (&runtime.logs, runtime.output.clone())
            } else {
                (&runtime.output, runtime.logs.clone())
            };
            good.write_all(b"kept").unwrap();
            let _ = std::panic::catch_unwind(|| {
                let _guard = broken.0.lock().unwrap();
                panic!("poison fixture");
            });
            let result = if primary {
                Err(FinishedError::Message("guest".into()))
            } else {
                Ok(Output::Unit)
            };
            let (Arm::Err(FinishedError::Message(error)), display, Logs::Plain(diagnostic)) =
                capture(&runtime, result)
            else {
                panic!("expected drain error")
            };
            if primary {
                assert_eq!(error, "guest");
            } else {
                assert!(error.contains("lock poisoned"));
            }
            assert_eq!(if logs { display } else { diagnostic }, "kept");
        }
    }
}

#[derive(Default)]
pub(in crate::worker) struct Pair {
    pub frames: Mutex<Vec<Vec<u8>>>,
    pub flushes: Mutex<usize>,
    stages: Mutex<usize>,
    fail_stage: usize,
    fault: Option<StreamFault>,
}

impl FrameIo for Pair {
    fn input(&self) -> impl Read + '_ {
        io::empty()
    }
    fn output(&self) -> impl Write + '_ {
        self
    }
    fn staging(&self, _: Phase, _: &impl serde::Serialize) {
        *self.stages.lock().unwrap() += 1;
    }
    fn reserve(&self, _: Phase, bytes: &mut Vec<u8>, size: usize) -> Result<(), TryReserveError> {
        if *self.stages.lock().unwrap() == self.fail_stage {
            return Err(capacity_overflow());
        }
        bytes.try_reserve_exact(size)
    }
}
impl Write for &Pair {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut frames = self.frames.lock().unwrap();
        if self.fault == Some(StreamFault::Write) && !frames.is_empty() {
            return Err(StreamFault::Write.error());
        }
        frames.push(bytes.to_vec());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        *self.flushes.lock().unwrap() += 1;
        if self.fault == Some(StreamFault::Flush) {
            return Err(StreamFault::Flush.error());
        }
        Ok(())
    }
}

#[test]
fn pair_stages_before_output_and_never_retries() {
    for (fail_stage, fault) in [
        (1, None),
        (2, None),
        (0, Some(StreamFault::Write)),
        (0, Some(StreamFault::Flush)),
        (0, None),
    ] {
        let io = Pair {
            fail_stage,
            fault,
            ..Default::default()
        };
        let result = send_result(
            &io,
            Arm::Err(FinishedError::Message("error".into())),
            "display".into(),
            Logs::Plain("log".into()),
            protocol::Layout {
                legacy: 0,
                encoding: Encoding::Prefix,
                compact_output: false,
                len: 0,
                escaped_output: 7,
            },
            Phase::Finished,
        );
        let frames = io.frames.lock().unwrap();
        let flushes = *io.flushes.lock().unwrap();
        if fail_stage != 0 {
            assert_reserve(&result.unwrap_err(), Phase::Finished);
            assert!(frames.is_empty());
            assert_eq!(flushes, 0);
        } else {
            assert_eq!(frames[0], legacy_frame(r#"{"Prefix":{"Err":"error"}}"#));
            if fault == Some(StreamFault::Write) {
                assert_eq!(frames.len(), 1);
                assert_eq!(flushes, 0);
            } else {
                assert_eq!(frames.len(), 2);
                assert_eq!(
                    frames[1],
                    legacy_frame(
                        r#"{"Finished":{"result":"Prefixed","output":"display","logs":"log"}}"#
                    )
                );
                assert_eq!(flushes, 1);
            }
            if let Some(fault) = fault {
                fault.assert_cause(
                    &result.unwrap_err(),
                    if fault == StreamFault::Write {
                        "write Steel worker response"
                    } else {
                        "flush Steel worker response"
                    },
                );
            } else {
                result.unwrap();
            }
        }
    }
}

#[test]
fn typed_worker_ops_admission_precedes_projection_and_only_one_flushes() {
    const STATE: &str = r#"{"Finished":{"result":{"Ok":{"Lifecycle":{"render_requested":false,"loaded":false,"busy":true}}},"output":"","logs":""}}"#;
    const RAW: &str = r#"{"Finished":{"Ok":{"Value":["ignored"]}}}"#;
    for (function, request) in [
        (
            "bind",
            r#"{"Call":{"BindNamedSteelWorkerToHandler":"task"}}"#,
        ),
        (
            "event",
            r#"{"Call":{"DeliverEventToNamedSteelWorker":"Visible"}}"#,
        ),
        (
            "message",
            r#"{"Call":{"WorkerMessage":{"name":"a","payload":"b"}}}"#,
        ),
    ] {
        for capped in [false, true] {
            let (phase, reply) = if capped {
                (Phase::Fallback, FALLBACK)
            } else {
                (Phase::Finished, STATE)
            };
            for (reserve, fault) in [
                (false, None),
                (true, None),
                (false, Some(StreamFault::Write)),
                (false, Some(StreamFault::Flush)),
            ] {
                let mut steps = vec![ready(), call(request)];
                if !reserve {
                    steps.push(output_fault(phase, reply, fault));
                }
                steps.push(if reserve || fault.is_some() {
                    eval("99")
                } else {
                    Step::End
                });
                let fixture = Fixture::new(steps);
                fixture.lock().worker_setup = Some(format!(
                    r#"(set! yinz-worker-{function}
                    (lambda args (set! yinz-worker-pending #t) (list "ignored")))"#
                ));
                fixture.lock().cap_finished = capped;
                if reserve {
                    fixture.lock().reserve_fault = Some(phase);
                    assert_reserve(&fixture.run(), phase);
                    assert_unread_call(&fixture.lock());
                } else if let Some(fault) = fault {
                    fault.assert_cause(
                        &fixture.run(),
                        if fault == StreamFault::Write {
                            "write Steel worker response"
                        } else {
                            "flush Steel worker response"
                        },
                    );
                    assert_unread_call(&fixture.lock());
                } else {
                    fixture.complete();
                    assert_eq!(fixture.lock().flushes, [Phase::Ready, phase]);
                }
                let script = fixture.lock();
                assert_eq!(script.staged[0], RAW);
                if !reserve || capped {
                    assert_eq!(script.staged, [RAW, reply]);
                }
            }
        }
        let fixture = Fixture::new([
            ready(),
            call(request),
            output(Phase::CallbackRequest, REQUEST),
            input(Phase::CallbackReply, legacy_frame(REPLY)),
        ]);
        fixture.lock().worker_setup = Some(format!(
            r#"(set! yinz-worker-{function} (lambda args
            (with-handler (lambda (_) #f) {EXPRESSION})
            (with-handler (lambda (_) #f) {EXPRESSION}) "ignored"))"#
        ));
        fixture.lock().reserve_fault = Some(Phase::CallbackReply);
        assert_reserve(&fixture.run(), Phase::CallbackReply);
        let script = fixture.lock();
        assert_eq!(
            script.events,
            ["enter", "provisional", "enter", "suppressed"]
        );
        assert!(script.staged.is_empty());
    }
}

// Port errors now originate in the child, before the host receives the outcome.
#[test]
fn typed_worker_ops_drain_error_priority() {
    for (call, output, logs, expected, lines) in [
        (
            Ok(()),
            Ok("visible".into()),
            Err(anyhow!("log")),
            "reading Steel plugin diagnostics: log",
            vec!["visible"],
        ),
        (
            Ok(()),
            Err(anyhow!("out")),
            Ok("diagnostic".into()),
            "reading Steel plugin output: out",
            vec!["diagnostic"],
        ),
        (
            Ok(()),
            Err(anyhow!("out")),
            Err(anyhow!("log")),
            "reading Steel plugin output: out",
            vec![],
        ),
        (
            Err(anyhow!("call")),
            Err(anyhow!("out")),
            Err(anyhow!("log")),
            "call",
            vec![],
        ),
        (
            Err(anyhow!("call")),
            Ok("one\ntwo".into()),
            Err(anyhow!("log")),
            "call",
            vec!["one", "two"],
        ),
    ] {
        let (Arm::Err(FinishedError::Message(error)), display, Logs::Plain(diagnostic)) =
            finish_capture(
                call.map(|()| Output::Unit).map_err(operation_error),
                output,
                logs.map(Logs::Plain),
            )
        else {
            panic!("expected capture failure");
        };
        let reported = display
            .lines()
            .chain(diagnostic.lines())
            .collect::<Vec<_>>();
        assert_eq!(error, expected);
        assert_eq!(reported, lines);
    }
}

#[test]
fn scoped_hostcall_preflight_preserves_callback_error() {
    let request = r#"{"H":{"actor":{"id":2,"generation":null},"permission_id":null,"command":"GetPluginIds"}}"#;
    let limit = 71 + 1 + 4 + r#""GetPluginIds""#.len();
    assert!(request.len() < limit);
    let fixture = Fixture::new([
        ready(),
        eval(
            r#"(begin (yinz-async-enter 2)
            (with-handler (lambda (e) (error-object-message e))
              (yinz-command "GetPluginIds!")))"#,
        ),
        failure("serialize Steel worker frame"),
        eval(r#"(yinz-command "GetPluginIds")"#),
        output(Phase::CallbackRequest, request),
        input(Phase::CallbackReply, legacy_frame(REPLY)),
        eval_result(SUCCESS),
        Step::End,
    ]);
    fixture.lock().logical_limit = limit;
    fixture.complete();
    let script = fixture.lock();
    assert_eq!(script.events, ["enter", "executed", "enter", "executed"]);
    assert_finished_error(&script, "serialize Steel worker frame");
    script.assert_finished_eval(1, SUCCESS);
    assert_eq!(
        script.callback_errors,
        ["serialize Steel worker frame: Steel worker frame exceeds 96 MiB"]
    );
    assert_eq!(
        script.phases,
        [
            Phase::Ready,
            Phase::Call,
            Phase::Finished,
            Phase::Call,
            Phase::CallbackRequest,
            Phase::CallbackReply,
            Phase::Finished,
            Phase::Call
        ]
    );
    assert_eq!(script.reply_reservations, [REPLY.len()]);
    assert_eq!(
        script.flushes,
        [
            Phase::Ready,
            Phase::Finished,
            Phase::CallbackRequest,
            Phase::Finished
        ]
    );
    assert!(script.publication.is_none());
}

#[test]
fn describe_dispatch_and_drains() {
    let fixture = Fixture::new([
        ready(),
        call(r#"{"Call":{"DescribePaneV1":{"configuration":{"key":"value"}}}}"#),
        output(
            Phase::Finished,
            r#"{"Finished":{"result":{"Ok":{"Value":true}},"output":"p","logs":"P"}}"#,
        ),
        call(r#"{"Call":"DescribeNames"}"#),
        output(
            Phase::Finished,
            r#"{"Finished":{"result":{"Ok":{"Value":["value"]}},"output":"n","logs":"N"}}"#,
        ),
        Step::End,
    ]);
    fixture.lock().worker_setup = Some(
        r#"
        (define seen #f)
        (set! %async-loaded (lambda () (error "unexpected projection")))
        (set! yinz-pane-declared? (lambda (config)
          (when seen (error "duplicate"))
          (set! seen (hash-ref config "key"))
          (display "p") (yinz-raw-display "P" yinz-log-port) #t))
        (set! yinz-worker-names (lambda ()
          (display "n") (yinz-raw-display "N" yinz-log-port) (list seen)))"#
            .into(),
    );
    fixture.complete();
    assert_eq!(
        fixture.lock().flushes,
        [Phase::Ready, Phase::Finished, Phase::Finished]
    );
}

fn acting_step(tag: u8, request: &str) -> Step {
    input(
        Phase::Call,
        [
            b"YZA1".as_slice(),
            &[tag, 0, 0, 0, 7],
            &[0; 16],
            &legacy_frame(request),
        ]
        .concat(),
    )
}

// The text of a guest exception contains engine diagnostics. Check its
// discriminator, cause and both captures at flush, without fixing line numbers.
fn entry_error(phase: Phase) -> Step {
    Step::Output {
        phase,
        bytes: vec![],
        received: vec![],
        fault: None,
    }
}

#[test]
fn actor_call_entry_drain() {
    for (display, logs) in [(true, false), (false, true), (true, true)] {
        for throws in [false, true] {
            let fixture = Fixture::new([
                ready(),
                acting_step(1, r#"{"Call":"Tick"}"#),
                entry_error(Phase::Finished),
                eval("bodies"),
                eval_result("0"),
                Step::End,
            ]);
            fixture.lock().drain_fault = (display, logs);
            fixture.lock().worker_setup = Some(format!(
                r#"
              (define bodies 0)
              (set! yinz-async-poll (lambda () (set! bodies (+ bodies 1)) #f))
              (set! yinz-async-enter (lambda (a) (display "visible") (yinz-log "diagnostic") {}))"#,
                if throws {
                    r#"(error "hook threw")"#
                } else {
                    "json-null"
                }
            ));
            fixture.complete();
            let script = fixture.lock();
            assert_eq!(
                script.flushes,
                [Phase::Ready, Phase::Finished, Phase::Finished]
            );
            let [(message, out, log)] = script.entries.as_slice() else {
                panic!()
            };
            assert!(
                message.contains(if throws {
                    "hook threw"
                } else if display {
                    "reading Steel plugin output: display read"
                } else {
                    "reading Steel plugin diagnostics: log read"
                }),
                "{message}"
            );
            assert_eq!(out, if display { "" } else { "visible" });
            assert_eq!(log, if logs { "" } else { "diagnostic\n" });
        }
    }
}

#[test]
fn actor_call_entry_failures() {
    for capped in [false, true] {
        let phase = if capped {
            Phase::Fallback
        } else {
            Phase::Finished
        };
        let fixture = Fixture::new([
            ready(),
            acting_step(1, r#"{"Call":"Tick"}"#),
            entry_error(phase),
            Step::End,
        ]);
        fixture.lock().worker_setup = Some(format!(
            r#"
          (set! yinz-async-poll (lambda () (yinz-command "forbidden")))
          (set! yinz-async-enter (lambda (a) {}))"#,
            if capped {
                r#""ignored""#
            } else {
                r#"(error "entry failed")"#
            }
        ));
        fixture.lock().cap_finished = capped;
        fixture.complete();
        let script = fixture.lock();
        assert_eq!(script.flushes, [Phase::Ready, phase]);
        assert!(script.executions.is_empty());
        assert!(script.entries[0].0.contains(if capped {
            FINISHED_LIMIT_MESSAGE
        } else {
            "entry failed"
        }));
    }
    let pair = Pair::default();
    send_result(
        &pair,
        Arm::Ent("primary".into()),
        "visible".into(),
        Logs::Plain("log".into()),
        protocol::Layout {
            legacy: 0,
            encoding: Encoding::Prefix,
            compact_output: false,
            len: 0,
            escaped_output: 7,
        },
        Phase::Finished,
    )
    .unwrap();
    assert_eq!(*pair.flushes.lock().unwrap(), 1);
    assert_eq!(
        *pair.frames.lock().unwrap(),
        [
            legacy_frame(r#"{"Prefix":{"Ent":"primary"}}"#),
            legacy_frame(r#"{"Finished":{"result":"Prefixed","output":"visible","logs":"log"}}"#)
        ]
    );
}

#[test]
fn actor_call_entry_callback_reservation() {
    let fixture = Fixture::new([ready(), acting_step(1, r#"{"Call":"Tick"}"#), eval("99")]);
    fixture.lock().worker_setup = Some(
        r#"(set! yinz-async-enter (lambda (a)
        (with-handler (lambda (_) (error "secondary")) (yinz-command "probe"))))"#
            .into(),
    );
    fixture.lock().reserve_fault = Some(Phase::CallbackRequest);
    fixture.lock().publication = Some((
        format!(
            "\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError {}\x1f\n",
            capacity_overflow()
        ),
        true,
    ));
    assert_reserve(&fixture.run(), Phase::CallbackRequest);
    let script = fixture.lock();
    assert_unread_call(&script);
    assert_eq!(script.events, ["enter", "published", "provisional"]);
    assert_eq!(script.flushes, [Phase::Ready]);
    assert!(script.staged.is_empty());
}

#[test]
fn actor_call_outer_read() {
    for (tag, req) in [
        (1, r#"{"Next":"Tick"}"#),
        (3, r#"{"Next":"Tick"}"#),
        (1, r#"{"Call":"UnloadStatus"}"#),
        (1, r#"{"Call":{"DescribePaneV1":{"configuration":{}}}}"#),
        (1, r#"{"Call":"DescribeNames"}"#),
        (3, r#"{"Call":"Cancel"}"#),
        (1, r#"{"Call":{"Invoke":["x",[]]}}"#),
        (1, r#"{"HostReply":{"Ok":null}}"#),
    ] {
        let fixture = Fixture::new([ready(), acting_step(tag, req), eval("99")]);
        let error = fixture.run();
        assert!(error.to_string().contains("unexpected Steel"));
        assert_unread_call(&fixture.lock());
        assert_eq!(fixture.lock().flushes, [Phase::Ready]);
    }
    let fixture = Fixture::new([ready(), acting_step(1, r#"{"Call":"Tick"}"#)]);
    fixture.lock().reserve_fault = Some(Phase::Call);
    assert_reserve(&fixture.run(), Phase::Call);
    assert_eq!(fixture.lock().reserve_hits, [(Phase::Call, 15)]);
    assert_eq!(fixture.lock().reads.iter().map(|r| r.2).sum::<usize>(), 29);
}

#[test]
fn actor_call_group_captures() {
    let fixture = Fixture::new([
        ready(),
        acting_step(1, r#"{"Call":"Tick"}"#),
        output(
            Phase::Finished,
            r#"{"Finished":{"result":{"Ok":{"Lifecycle":{"render_requested":false,"loaded":false}}},"output":"entrybody","logs":"a\nb\n"}}"#,
        ),
        acting_step(3, r#"{"Next":"Tick"}"#),
        output(
            Phase::Finished,
            r#"{"Finished":{"result":{"Ok":{"Lifecycle":{"render_requested":false,"loaded":false}}},"output":"body","logs":"b\n"}}"#,
        ),
        Step::End,
    ]);
    fixture.lock().worker_setup = Some(
        r#"
      (set! yinz-async-enter (lambda (a) (display "entry") (yinz-log "a")))
      (set! yinz-async-poll (lambda () (display "body") (yinz-log "b") #f))"#
            .into(),
    );
    fixture.complete();
    assert_eq!(
        fixture.lock().flushes,
        [Phase::Ready, Phase::Finished, Phase::Finished]
    );
    for replace in [false, true] {
        let entry = Logs::Web(WebLogs {
            raw: "aé".into(),
            written: 3,
            keep: 8,
            suffix: Suffix::Replace("first".into()),
        });
        let body = Logs::Web(WebLogs {
            raw: String::new(),
            written: 1,
            keep: 7,
            suffix: if replace {
                Suffix::Replace("last".into())
            } else {
                Suffix::Unchanged
            },
        });
        let Logs::Web(WebLogs {
            raw,
            written,
            keep,
            suffix: Suffix::Replace(suffix),
        }) = entry.followed_by(body, 5)
        else {
            panic!()
        };
        assert_eq!((raw.as_str(), written, keep), ("a", 4, 7));
        assert_eq!(suffix, if replace { "last" } else { "first" });
    }
}

use yinz_plugin_protocol::v1 as v;
fn acting_wire() -> Wire {
    acting_mode(true)
}
fn acting_mode(native: bool) -> Wire {
    let mut w = Wire::new(
        super::super::compat::Limits::REDUCED,
        v::Hello::new(native),
        v::Ready::steel(native),
    )
    .unwrap();
    w.session
        .initialize(&v::Initialize {
            exchange_id: 2,
            plugin: v::Plugin {
                id: 1,
                generation: 1,
                location: Default::default(),
            },
            role: v::Role::Parent,
            entry: None,
            root: "/".into(),
            server: v::ServerMetadata {
                binary: "yinz".into(),
                session: None,
                incarnation: None,
            },
            runner: json!(null),
        })
        .unwrap();
    w.session
        .finish(&mut v::Finished::success(2, v::Value::Unit))
        .unwrap();
    w.session
        .call(&v::Call {
            exchange_id: 3,
            generation: 1,
            actor: Some(v::Actor {
                id: 7,
                generation: None,
            }),
            entry: v::Entry::Enter,
            group: v::Group::Start,
            operation: v::Operation::Tick,
        })
        .unwrap();
    w
}

#[test]
fn v1_grants_and_control_boundaries() {
    let control = super::super::compat::control(3, 4);
    let bytes = [control.as_slice(), &legacy_frame("{}")].concat();
    for n in [0, 1, 3, 4, 19, 20, 23] {
        assert!(Wire::record_from(&bytes[..n], true, 3, 4).is_err())
    }
    for (current, next) in [(2, 4), (3, 3), (3, 0), (4, 5)] {
        assert!(Wire::record_from(&bytes[..], true, current, next).is_err())
    }
    for native in [false, true] {
        let (private, mut reader) = Wire::record_from(&bytes[..], native, 3, 4).unwrap();
        assert_eq!(private, native);
        let value = v::CODEC.read_json::<Value>(&mut reader);
        if native {
            assert_eq!(value.unwrap(), json!({}))
        } else {
            assert!(value.is_err())
        }
    }
}

#[test]
fn v1_nested_failure_is_sticky() {
    for native in [false, true] {
        shipping_callback_failure(native, false);
        shipping_callback_failure(native, true);
    }
    for bytes in [
        vec![],
        legacy_frame("{"),
        legacy_frame(r#"{"HostReply":{"exchange_id":2,"next_id":4,"reply":{"Ok":true}}}"#),
        legacy_frame(r#"{"HostReply":{"exchange_id":3,"next_id":5,"reply":{"Ok":true}}}"#),
        legacy_frame(r#"{"HostReply":{"exchange_id":3,"next_id":4,"reply":{"Err":false}}}"#),
    ] {
        let mut wire = acting_wire();
        let request = || Response::BareHostCall(json!("GetYinzVersion"));
        assert!(wire
            .callback_with(request(), |w, _, _| w.decode_reply(false, bytes.as_slice()))
            .is_err());
        assert!(wire
            .callback_with(request(), |_, _, _| panic!("second callback after failure"))
            .is_err());
        assert!(wire.check().is_err());
        assert!(wire.check().is_err());
    }
}

#[test]
fn v1_caught_refusal_and_matched_error_recover() {
    let mut w = acting_wire();
    assert!(w
        .callback_with(
            Response::BareHostCall(json!("x".repeat(8192))),
            |_, _, _| panic!()
        )
        .is_err());
    for (id, reply) in [(3, Err("denied".to_owned())), (4, Ok(json!("answer")))] {
        let out=w.callback_with(Response::BareHostCall(json!("GetYinzVersion")),|state,msg,_|{
            assert_eq!(serde_json::to_value(msg).unwrap(),json!({"HostCall":{"exchange_id":id,"command":"GetYinzVersion","permission_id":null}}));
            let bytes=legacy_frame(&json!({"HostReply":{"exchange_id":id,"next_id":id+1,"reply":reply}}).to_string());
            state.decode_reply(false,&bytes[..])
        }).unwrap();
        let Request::HostReply(actual) = out else {
            panic!()
        };
        assert_eq!(actual, reply);
        w.check().unwrap();
    }
    for (command, reply) in [
        (json!({"FsRead":{}}), Err("file unavailable".into())),
        (json!({"FsRead":{}}), Ok(json!({"$yinz-bytes":"AID/"}))),
        (
            json!("GetSessionEnvironmentVariables"),
            Ok(json!({"$yinz-bytes":"%"})),
        ),
    ] {
        let out = w
            .callback_with(Response::BareHostCall(command), |state, _, _| {
                Ok(v::HostReply {
                    exchange_id: state.session.current(),
                    next_id: state.session.next_id()?,
                    reply: reply.clone(),
                })
            })
            .unwrap();
        let Request::HostReply(actual) = out else {
            panic!()
        };
        assert_eq!(actual, reply);
        w.check().unwrap();
    }
    w.session
        .finish(&mut v::Finished::success(8, v::Value::Unit))
        .unwrap();
}

#[test]
fn v1_guest_scope_original_cost_and_normalization() {
    let canonical = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    for spelling in [
        canonical.to_uppercase(),
        canonical.replace('-', ""),
        format!("{{{canonical}}}"),
        format!("urn:uuid:{canonical}"),
    ] {
        let mut w = acting_wire();
        let cost = 85 + spelling.len() + 2 + 1 + 4 + 2;
        let request = |over| Response::HostCall {
            actor: Some(v::Actor {
                id: 2,
                generation: Some(spelling.clone()),
            }),
            permission_id: None,
            command: json!("x".repeat(8192 - cost + over)),
        };
        assert!(w.callback_with(request(1), |_, _, _| panic!()).is_err());
        w.callback_with(request(0), |_, msg, n| {
            assert_eq!(n, Some(spelling.len() + 2));
            let v::RunnerMessage::HostCall(c) = msg else {
                panic!()
            };
            assert_eq!(
                c.actor.flatten().unwrap().generation.as_deref(),
                Some(canonical)
            );
            Ok(v::HostReply {
                exchange_id: 3,
                next_id: 4,
                reply: Ok(Value::Null),
            })
        })
        .unwrap();
        w.check().unwrap();
    }
}

// A completed initialization, then one acting Update, a finite catch and a queued
// later turn. Only the outer loop advances the input cursor.
struct CallbackIo {
    wire: Mutex<Wire>,
    input: Mutex<Cursor<Vec<u8>>>,
    output: Mutex<Vec<u8>>,
    events: Mutex<Vec<&'static str>>,
    reserve_fault: bool,
    plugin: String,
}
impl Read for &CallbackIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.input.lock().unwrap().read(buf)
    }
}
impl Write for &CallbackIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.output.lock().unwrap().write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl FrameIo for Arc<CallbackIo> {
    fn wire(&self) -> Option<&Mutex<Wire>> {
        Some(&self.wire)
    }
    fn setup(&self, runtime: &mut Runtime) {
        runtime.eval(&self.plugin).unwrap();
    }
    fn input(&self) -> impl Read + '_ {
        self.as_ref()
    }
    fn output(&self) -> impl Write + '_ {
        self.as_ref()
    }
    fn staging(&self, phase: Phase, value: &impl serde::Serialize) {
        assert_eq!(phase, Phase::CallbackRequest);
        let msg = serde_json::to_value(value).unwrap();
        self.events.lock().unwrap().push(if msg.get("H").is_some() {
            "private"
        } else {
            assert!(msg.get("HostCall").is_some());
            "public"
        });
    }
    fn reserve(
        &self,
        phase: Phase,
        bytes: &mut Vec<u8>,
        size: usize,
    ) -> std::result::Result<(), TryReserveError> {
        if self.reserve_fault && phase == Phase::CallbackRequest {
            return Err(capacity_overflow());
        }
        bytes.try_reserve_exact(size)
    }
    fn publish(&self, bytes: &[u8]) -> bool {
        assert_eq!(
            bytes,
            format!(
                "\x1eYINZ-STEEL/1 CallbackRequest HostCall EncodeReserve TryReserveError {}\x1f\n",
                capacity_overflow()
            )
            .as_bytes()
        );
        self.events.lock().unwrap().push("record");
        true
    }
    fn entering(&self, _: &Response) {
        self.events.lock().unwrap().push("enter");
    }
    fn provisional(&self, pending: bool) {
        self.events
            .lock()
            .unwrap()
            .push(if pending { "suppressed" } else { "provisional" });
    }
}
fn shipping_callback_failure(native: bool, reserve_fault: bool) {
    let mut wire = acting_mode(native);
    wire.session
        .finish(&mut v::Finished::success(3, v::Value::Unit))
        .unwrap();
    let command = if native && reserve_fault {
        // A legacy-eligible callback whose public envelope exceeds the reduced frame.
        r#"(make-string 8114 #\x)"#
    } else {
        r#"(hash "FsRead" (hash))"#
    };
    let plugin = format!(
        r#"(define (update event)
        (with-handler (lambda (e) #f) (yinz-command {command}))
        (with-handler (lambda (e) #f) (yinz-command "GetYinzVersion"))
        #f)"#
    );
    let call = |id| {
        v::CODEC
            .encode_json(&json!({"Call":{
                "exchange_id": id, "generation": 1, "actor":{"id":7,"generation":null},
                "operation":{"Update":{"event":"InputReceived"}}
            }}))
            .unwrap()
    };
    let mut input = call(4);
    if !reserve_fault {
        // Fit the private body while forcing the public envelope over 8192.
        let marker = "%".repeat(if native { 8130 } else { 1 });
        let reply = Ok(json!({"$yinz-bytes":marker}));
        let public = v::HostMessage::HostReply(v::HostReply {
            exchange_id: 4,
            next_id: 5,
            reply: reply.clone(),
        });
        let codec = FrameCodec::new(8192);
        if native {
            assert!(v::measure(&public).unwrap() > 8192);
            input.extend(super::super::compat::control(4, 5));
            input.extend(codec.encode_json(&Request::HostReply(reply)).unwrap());
        } else {
            input.extend(codec.encode_json(&public).unwrap());
        }
    }
    let expected = input.len();
    input.extend(call(6));
    let io = Arc::new(CallbackIo {
        wire: Mutex::new(wire),
        input: Mutex::new(Cursor::new(input)),
        output: Mutex::default(),
        events: Mutex::default(),
        reserve_fault,
        plugin,
    });
    let error = run(io.clone()).unwrap_err();
    assert_eq!(
        io.input.lock().unwrap().position() as usize,
        expected,
        "{error:#}"
    );
    let out = io.output.lock().unwrap();
    let mut bytes = out.as_slice();
    assert!(matches!(
        v::CODEC.read_json(&mut bytes).unwrap(),
        v::RunnerMessage::Ready(_)
    ));
    if reserve_fault {
        assert_reserve(&error, Phase::CallbackRequest);
        assert_eq!(
            *io.events.lock().unwrap(),
            [
                "enter",
                if native { "private" } else { "public" },
                "record",
                "provisional",
                "enter",
                "suppressed"
            ]
        );
    } else {
        assert!(
            format!("{error:#}").contains("decoding FsRead success reply"),
            "{error:#}"
        );
        assert_eq!(*io.events.lock().unwrap(), ["enter", "public", "enter"]);
        assert!(matches!(
            v::CODEC.read_json(&mut bytes).unwrap(),
            v::RunnerMessage::HostCall(_)
        ));
    }
    assert!(bytes.is_empty());
    assert_eq!(io.wire.lock().unwrap().session.current(), 4);
}
