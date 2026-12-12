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

const ORIGIN: &str = "yinz-module:main.scm";
const READY: &str = r#"{"Finished":{"Ok":"Ready"}}"#;
const FALLBACK: &str = r#"{"Finished":{"Err":"result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB"}}"#;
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

fn eval(source: &str, origin: Option<&str>) -> Step {
    call(&json!({"Call":{"Eval":{"source":source,"path":null,"origin":origin}}}).to_string())
}

fn eval_result(value: &str) -> Step {
    output(
        Phase::Finished,
        &format!(
            r#"{{"Finished":{{"Ok":{{"Eval":{{"values":[{}],"output":""}}}}}}}}"#,
            json!(value)
        ),
    )
}

fn eval_error(message: &str) -> Step {
    output(
        Phase::Finished,
        &json!({"Finished":{"Err":message}}).to_string(),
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
    cap_request: bool,
    caps: Vec<(Phase, usize)>,
    verify_callback_stream: Option<StreamFault>,
    verify_callback_decode: bool,
    callback_errors: Vec<String>,
    executions: Vec<Execution>,
    finished: Vec<std::result::Result<Output, String>>,
}

impl Fixture {
    fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self(Arc::new(Mutex::new(Script {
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
            cap_request: false,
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
        if phase == Phase::CallbackRequest && std::mem::take(&mut script.cap_request) {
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

    fn staging(&self, phase: Phase, response: &Response) {
        if phase == Phase::Fallback {
            let script = self.lock();
            assert_eq!(script.caps, [(Phase::Finished, 100_663_296)]);
            assert_eq!(script.executions.last(), Some(&Execution::Text(16_777_216)));
            assert_eq!(serde_json::to_string(response).unwrap(), FALLBACK);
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
            Ok(
                Output::Text(text) | Output::RenderBeforeLoad(text) | Output::RenderLoaded(text),
            ) => Execution::Text(text.len()),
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
        assert_eq!(
            &buffer[..count],
            &bytes[received.len()..received.len() + count]
        );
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
            script.finished.push(result);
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
    let fixture = Fixture::new([eval("42", None)]);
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
        let fixture = Fixture::new([output_fault(Phase::Ready, READY, fault), eval("42", None)]);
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
                bytes: Cursor::new(legacy_frame(r#"{"Call":"Logs"}"#)),
                fault: Some(fault),
            },
            eval("42", None),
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
    let fixture = Fixture::new([
        ready(),
        input(Phase::Call, legacy_frame("]")),
        eval("42", None),
    ]);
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

    let fixture = Fixture::new([ready(), call(r#"{"Call":"Logs"}"#)]);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Callback {
    Host,
    Resolver,
    Source,
}

impl Callback {
    const ALL: [Self; 3] = [Self::Host, Self::Resolver, Self::Source];

    fn expression(self) -> &'static str {
        match self {
            Self::Host => r#"(yinz-command "probe")"#,
            Self::Resolver => r#"(yinz-plugin-resolve "./constant.scm")"#,
            Self::Source => unreachable!("source imports are prepared before evaluation"),
        }
    }

    fn request(self) -> &'static str {
        match self {
            Self::Host => r#"{"HostCall":"probe"}"#,
            Self::Resolver => r#"{"ResolverRequest":"./constant.scm"}"#,
            Self::Source => {
                r#"{"SourceRequest":{"origin":"yinz-module:main.scm","specifier":"./constant.scm"}}"#
            },
        }
    }

    fn reply(self) -> &'static str {
        match self {
            Self::Host => r#"{"HostReply":{"Ok":"host success"}}"#,
            Self::Resolver => r#"{"ResolverReply":{"Ok":"resolver success"}}"#,
            Self::Source => {
                r#"{"SourceReply":{"Ok":{"id":"yinz-module:constant.scm","source":"(provide constant) (define constant 42)"}}}"#
            },
        }
    }

    fn success(self) -> &'static str {
        match self {
            Self::Host => "\"host success\"",
            Self::Resolver => "\"resolver success\"",
            Self::Source => "42",
        }
    }

    fn call(self, expression: &str) -> Step {
        if self == Self::Source {
            return eval(
                r#"(require "./constant.scm") (yinz-command "body must not run") constant"#,
                Some(ORIGIN),
            );
        }
        eval(expression, None)
    }

    fn caught(self, after: &str) -> Step {
        if self == Self::Source {
            return self.call("");
        }
        self.call(&format!(
            "(with-handler (lambda (error) (error-object-message error)) {}) {after}",
            self.expression()
        ))
    }

    fn source_error(message: &str) -> String {
        format!("resolve \"./constant.scm\" from yinz-module:main.scm: {message}")
    }

    fn failure(self, message: &str) -> Step {
        if self == Self::Source {
            return eval_error(&Self::source_error(message));
        }
        eval_result(&format!("\"{message}\""))
    }

    fn assert_finished_error(self, script: &Script, message: &str) {
        if self == Self::Source {
            assert_eq!(
                script.finished[0].as_ref().err(),
                Some(&Self::source_error(message))
            );
        } else {
            script.assert_finished_eval(0, &format!("\"{message}\""));
        }
    }

    fn recovery(self) -> [Step; 4] {
        // The second call has its own result and is read only after the first Finished flushes.
        let call = match self {
            Self::Source => eval(r#"(require "./constant.scm") constant"#, Some(ORIGIN)),
            _ => self.call(self.expression()),
        };
        [
            call,
            output(Phase::CallbackRequest, self.request()),
            input(Phase::CallbackReply, legacy_frame(self.reply())),
            eval_result(self.success()),
        ]
    }
}

fn callback_reserve(callback: Callback, phase: Phase) {
    callback_fault(callback, phase, false, true);
    if phase == Phase::CallbackRequest {
        callback_fault(callback, phase, true, true);
    }
}

#[test]
fn callback_encode_reserve_publication_failure() {
    for callback in Callback::ALL {
        callback_fault(callback, Phase::CallbackRequest, true, false);
    }
}

fn callback_fault(callback: Callback, phase: Phase, later: bool, success: bool) {
    let expected = if phase == Phase::CallbackReply {
        "reserve Steel worker frame payload buffer"
    } else {
        "reserve Steel worker frame encoding buffer"
    };
    let after = match callback {
        Callback::Host => {
            r#"(with-handler (lambda (error) (error-object-message error)) (yinz-plugin-resolve "./constant.scm"))"#
        },
        Callback::Resolver => {
            r#"(with-handler (lambda (error) (error-object-message error)) (yinz-command "never sent"))"#
        },
        Callback::Source => "",
    };
    let mut steps = vec![ready(), callback.caught(after)];
    if phase == Phase::CallbackReply {
        steps.push(output(Phase::CallbackRequest, callback.request()));
        steps.push(input(Phase::CallbackReply, legacy_frame(callback.reply())));
    }
    steps.push(eval("99", None));
    let fixture = Fixture::new(steps);
    fixture.lock().reserve_fault = Some(phase);
    fixture.lock().later_growth = later;
    let mut events = vec!["enter"];
    if phase == Phase::CallbackRequest {
        let kind = match callback {
            Callback::Host => "HostCall",
            Callback::Resolver => "ResolverRequest",
            Callback::Source => "SourceRequest",
        };
        let record = format!(
            "\x1eYINZ-STEEL/1 CallbackRequest {kind} EncodeReserve TryReserveError {}\x1f\n",
            capacity_overflow()
        );
        fixture.lock().publication = Some((record, success));
        events.push(if success { "published" } else { "failed" });
    }
    events.push("provisional");
    if callback != Callback::Source {
        events.extend(["enter", "suppressed"]);
    }
    events.push("executed");
    assert_reserve(&fixture.run(), phase);
    let script = fixture.lock();
    assert_eq!(script.events, events);
    assert!(script.publication.is_none());
    if phase == Phase::CallbackReply {
        assert_eq!(script.reserve_hits, [(phase, callback.reply().len())]);
        assert_eq!(script.reply_reservations, [callback.reply().len()]);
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
    let execution = if callback == Callback::Source {
        Execution::Error(Callback::source_error(expected))
    } else {
        Execution::Eval(vec![format!("\"{expected}\""); 2], String::new())
    };
    assert_eq!(script.executions, [execution]);
}

#[test]
fn host_reply_read_reservation_failure_exits_worker_loop() {
    callback_reserve(Callback::Host, Phase::CallbackReply);
}
#[test]
fn resolver_reply_read_reservation_failure_exits_worker_loop() {
    callback_reserve(Callback::Resolver, Phase::CallbackReply);
}
#[test]
fn source_reply_read_reservation_failure_exits_worker_loop() {
    callback_reserve(Callback::Source, Phase::CallbackReply);
}
#[test]
fn host_call_staging_reservation_failure_exits_worker_loop() {
    callback_reserve(Callback::Host, Phase::CallbackRequest);
}
#[test]
fn resolver_request_staging_reservation_failure_exits_worker_loop() {
    callback_reserve(Callback::Resolver, Phase::CallbackRequest);
}
#[test]
fn source_request_staging_reservation_failure_exits_worker_loop() {
    callback_reserve(Callback::Source, Phase::CallbackRequest);
}

fn unexpected_reply(callback: Callback, reply: &str, diagnostic: &str) {
    let fixture = Fixture::new(
        [
            ready(),
            callback.caught(""),
            output(Phase::CallbackRequest, callback.request()),
            input(Phase::CallbackReply, legacy_frame(reply)),
            callback.failure(diagnostic),
        ]
        .into_iter()
        .chain(callback.recovery())
        .chain([Step::End]),
    );
    fixture.complete();
    let script = fixture.lock();
    callback.assert_finished_error(&script, diagnostic);
    script.assert_finished_eval(1, callback.success());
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
    unexpected_reply(
        Callback::Host,
        r#"{"ResolverReply":{"Ok":"wrong reply"}}"#,
        "expected Steel host reply",
    );
}
#[test]
fn resolver_callback_rejects_unexpected_reply_and_keeps_worker_loop() {
    unexpected_reply(
        Callback::Resolver,
        r#"{"HostReply":{"Ok":"wrong reply"}}"#,
        "expected Steel plugin location reply",
    );
}
#[test]
fn source_callback_rejects_unexpected_reply_and_keeps_worker_loop() {
    unexpected_reply(
        Callback::Source,
        r#"{"ResolverReply":{"Ok":"wrong reply"}}"#,
        "expected Steel module source reply",
    );
}

#[test]
fn callback_request_cap_preserves_legacy_wire_and_worker_loop() {
    for callback in Callback::ALL {
        let mut steps = vec![ready()];
        if callback == Callback::Source {
            steps.push(callback.caught(""));
            steps.push(
                callback.failure("serialize Steel worker frame: Steel worker frame exceeds 96 MiB"),
            );
            steps.extend(callback.recovery());
        } else {
            let caught = format!(
                "(define cap-message (with-handler (lambda (error) (error-object-message error)) {}))
                 (if (equal? cap-message \"serialize Steel worker frame\") {} (error cap-message))",
                callback.expression(), callback.expression()
            );
            steps.extend([
                callback.call(&caught),
                output(Phase::CallbackRequest, callback.request()),
                input(Phase::CallbackReply, legacy_frame(callback.reply())),
                eval_result(callback.success()),
                eval("123", None),
                eval_result("123"),
            ]);
        }
        steps.push(Step::End);
        let fixture = Fixture::new(steps);
        fixture.lock().cap_request = true;
        fixture.complete();
        let script = fixture.lock();
        if callback == Callback::Source {
            callback.assert_finished_error(
                &script,
                "serialize Steel worker frame: Steel worker frame exceeds 96 MiB",
            );
            script.assert_finished_eval(1, callback.success());
        } else {
            script.assert_finished_eval(0, callback.success());
            script.assert_finished_eval(1, "123");
        }
        assert_eq!(script.caps, [(Phase::CallbackRequest, 1)]);
        assert_eq!(
            script.callback_errors,
            ["serialize Steel worker frame: Steel worker frame exceeds 96 MiB"]
        );
        assert_eq!(script.reply_reservations, [callback.reply().len()]);
        assert_eq!(
            script
                .flushes
                .iter()
                .filter(|phase| **phase == Phase::CallbackRequest)
                .count(),
            1
        );
    }
}

fn callback_reply_cap(callback: Callback) {
    let fixture = Fixture::new([
        ready(),
        callback.caught(""),
        output(Phase::CallbackRequest, callback.request()),
        input(Phase::CallbackReply, vec![0x06, 0, 0, 1]),
        callback.failure("Steel worker frame exceeds 96 MiB"),
        Step::End,
    ]);
    fixture.complete();
    let script = fixture.lock();
    callback.assert_finished_error(&script, "Steel worker frame exceeds 96 MiB");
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
    callback_reply_cap(Callback::Host);
}
#[test]
fn resolver_reply_cap_header_preserves_legacy_diagnostic() {
    callback_reply_cap(Callback::Resolver);
}
#[test]
fn source_reply_cap_header_preserves_legacy_diagnostic() {
    callback_reply_cap(Callback::Source);
}

#[test]
fn callback_stream_stages_preserve_context_and_original_causes() {
    for callback in Callback::ALL {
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
            let displayed = if callback == Callback::Source {
                &mapped
            } else {
                context
            };
            let mut steps = vec![
                ready(),
                callback.caught(""),
                output_fault(Phase::CallbackRequest, callback.request(), stream_fault),
            ];
            if stream_fault.is_none() {
                let bytes = legacy_frame(if fault.is_none() {
                    "]"
                } else {
                    callback.reply()
                });
                steps.push(Step::Input {
                    phase: Phase::CallbackReply,
                    bytes: Cursor::new(bytes),
                    fault,
                });
            }
            steps.push(callback.failure(displayed));
            if fault.is_none() {
                steps.extend(callback.recovery());
            }
            steps.push(Step::End);
            let fixture = Fixture::new(steps);
            fixture.lock().verify_callback_stream = fault;
            fixture.lock().verify_callback_decode = fault.is_none();
            fixture.complete();
            let script = fixture.lock();
            assert_eq!(script.callback_errors, [mapped], "{callback:?}, {fault:?}");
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
}

fn finished_stream_fault(fault: StreamFault) {
    let fixture = Fixture::new([
        ready(),
        eval("42", None),
        output_fault(
            Phase::Finished,
            r#"{"Finished":{"Ok":{"Eval":{"values":["42"],"output":""}}}}"#,
            fault,
        ),
        eval("99", None),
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
    let fixture = Fixture::new([ready(), eval("42", None), eval("99", None)]);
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
            eval(RENDER_SETUP, None),
            output(
                Phase::Finished,
                r#"{"Finished":{"Ok":{"Eval":{"values":[],"output":""}}}}"#,
            ),
            call(r#"{"Call":{"Render":[24,80]}}"#),
        ];
        if let Some(fault) = fault {
            steps.push(output_fault(Phase::Fallback, FALLBACK, fault));
        }
        steps.push(eval("99", None));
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
