use super::*;
use crate::{ServerMetadata, MAX_EVAL_BYTES};
use anyhow::Result;
use serde_json::json;
use std::{
    collections::TryReserveError,
    error::Error,
    io::{self, Cursor},
    sync::Mutex,
};

pub(in crate::worker) fn legacy_frame(payload: &str) -> Vec<u8> {
    let length = u32::try_from(payload.len()).unwrap().to_be_bytes();
    [length.as_slice(), payload.as_bytes()].concat()
}

pub(in crate::worker) fn capacity_overflow() -> TryReserveError {
    Vec::<u8>::new().try_reserve_exact(usize::MAX).unwrap_err()
}

pub(in crate::worker) fn assert_reserve(error: &anyhow::Error, phase: Phase) {
    let (context, staged) = match phase {
        Phase::Call | Phase::CallbackReply | Phase::ParentResponse => {
            ("read Steel worker frame", false)
        },
        _ => ("serialize Steel worker frame", true),
    };
    assert_eq!(error.to_string(), context);
    let frame = error.downcast_ref::<FrameError>().unwrap();
    assert!(
        match frame {
            FrameError::EncodeReserve(_) => staged,
            FrameError::ReadReserve(_) => !staged,
            _ => false,
        },
        "{error:#}"
    );
    let original = frame
        .source()
        .unwrap()
        .downcast_ref::<TryReserveError>()
        .unwrap();
    assert_eq!(*original, capacity_overflow());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::worker) enum StreamFault {
    Header,
    Body,
    Write,
    Flush,
}

impl StreamFault {
    fn kind(self) -> io::ErrorKind {
        match self {
            Self::Header => io::ErrorKind::ConnectionReset,
            Self::Body => io::ErrorKind::BrokenPipe,
            Self::Write => io::ErrorKind::PermissionDenied,
            Self::Flush => io::ErrorKind::TimedOut,
        }
    }

    pub(in crate::worker) fn error(self) -> io::Error {
        io::Error::new(self.kind(), self)
    }

    pub(in crate::worker) fn assert_cause(self, error: &anyhow::Error, context: &str) {
        assert_eq!(error.to_string(), context);
        let cause = error.downcast_ref::<io::Error>().unwrap();
        assert_eq!(cause.kind(), self.kind());
        assert_eq!(cause.get_ref().unwrap().downcast_ref(), Some(&self));
    }
}

impl std::fmt::Display for StreamFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "fixture {self:?} fault")
    }
}
impl Error for StreamFault {}

#[derive(Default)]
struct Probe {
    codec: Option<FrameCodec>,
    fault: Option<StreamFault>,
    reserve_fault: bool,
    input: Mutex<Cursor<Vec<u8>>>,
    reads: Mutex<Vec<usize>>,
    reservations: Mutex<Vec<usize>>,
    output: Mutex<Vec<u8>>,
    writes: Mutex<usize>,
    flushes: Mutex<usize>,
}

impl Probe {
    fn input(bytes: Vec<u8>) -> Self {
        Self {
            input: Mutex::new(Cursor::new(bytes)),
            ..Self::default()
        }
    }

    fn read<T: DeserializeOwned>(&self) -> Result<T> {
        self.read_frame(Phase::Call)
            .map_err(|error| frame_error(error, Phase::Call))
    }

    fn write(&self, value: &impl Serialize) -> Result<()> {
        self.write_frame(Phase::Ready, value)
            .map_err(|error| frame_error(error, Phase::Ready))
    }

    fn assert_no_output(&self) {
        assert_eq!(*self.writes.lock().unwrap(), 0);
        assert_eq!(*self.flushes.lock().unwrap(), 0);
        assert!(self.output.lock().unwrap().is_empty());
    }
}

impl FrameIo for Probe {
    fn input(&self) -> impl Read + '_ {
        self
    }
    fn output(&self) -> impl Write + '_ {
        self
    }

    fn codec(&self, _: Phase) -> FrameCodec {
        self.codec.unwrap_or(STEEL_CODEC)
    }

    fn reserve(
        &self,
        _: Phase,
        bytes: &mut Vec<u8>,
        size: usize,
    ) -> std::result::Result<(), TryReserveError> {
        self.reservations.lock().unwrap().push(size);
        if self.reserve_fault {
            return Err(capacity_overflow());
        }
        bytes.try_reserve_exact(size)
    }
}

impl Read for &Probe {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.reads.lock().unwrap().push(bytes.len());
        let mut input = self.input.lock().unwrap();
        let stage = if input.position() == 0 {
            StreamFault::Header
        } else {
            StreamFault::Body
        };
        if self.fault == Some(stage) {
            return Err(stage.error());
        }
        input.read(bytes)
    }
}

impl Write for &Probe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        *self.writes.lock().unwrap() += 1;
        if self.fault == Some(StreamFault::Write) {
            return Err(StreamFault::Write.error());
        }
        self.output.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        *self.flushes.lock().unwrap() += 1;
        if self.fault == Some(StreamFault::Flush) {
            return Err(StreamFault::Flush.error());
        }
        Ok(())
    }
}

pub(in crate::worker) fn assert_legacy_wire() {
    use Operation::*;
    for old in [
        r#"{"ResolverReply":{"Ok":"file:///constant.scm"}}"#,
        r#"{"SourceReply":{"Err":"unknown module"}}"#,
    ] {
        assert!(serde_json::from_str::<Request>(old).is_err());
    }
    for old in [
        r#"{"ResolverRequest":null}"#,
        r#"{"SourceRequest":{"origin":"yinz-module:main.scm","specifier":"./constant.scm"}}"#,
    ] {
        assert!(serde_json::from_str::<Response>(old).is_err());
    }
    let requests = [
        (
            r#"{"Call":{"Eval":{"source":"42","path":null,"root":null}}}"#,
            Request::Call(Eval {
                source: "42".into(),
                path: None,
                root: None,
            }),
        ),
        (
            r#"{"Call":{"Eval":{"source":"(+ 1 2)","path":"main.scm","root":{"entry":"main.scm","repository_root":null,"location":{"File":"main.scm"}}}}}"#,
            Request::Call(Eval {
                source: "(+ 1 2)".into(),
                path: Some("main.scm".into()),
                root: Some(Box::new(SourceParams {
                    entry: "main.scm".into(),
                    repository_root: None,
                    location: yinz_types::input::layout::RunPluginLocation::File("main.scm".into()),
                })),
            }),
        ),
        (
            r#"{"Call":{"Metadata":{"binary":"/opt/yinz","session":"fixture","incarnation":null}}}"#,
            Request::Call(Metadata(ServerMetadata {
                binary: "/opt/yinz".into(),
                session: Some("fixture".into()),
                incarnation: None,
            })),
        ),
        (
            r#"{"Call":{"Value":"answer"}}"#,
            Request::Call(Value("answer".into())),
        ),
        (
            r#"{"Call":{"Invoke":["echo",[42,"ready"]]}}"#,
            Request::Call(Invoke("echo".into(), vec![json!(42), json!("ready")])),
        ),
        (
            r#"{"Call":{"Load":{"enabled":true}}}"#,
            Request::Call(
                super::Load {
                    configuration: json!({"enabled":true}),
                    initial_render: false,
                }
                .into(),
            ),
        ),
        (
            r#"{"Call":{"Ldr1":{"enabled":true}}}"#,
            Request::Call(
                super::Load {
                    configuration: json!({"enabled":true}),
                    initial_render: true,
                }
                .into(),
            ),
        ),
        (r#"{"Call":"Tick"}"#, Request::Call(Tick)),
        (r#"{"Call":"UnloadStatus"}"#, Request::Call(UnloadStatus)),
        (r#"{"Call":"Cancel"}"#, Request::Call(Cancel)),
        (
            r#"{"Call":{"RetireClient":{"id":4,"generation":null}}}"#,
            Request::Call(RetireClient(Actor {
                id: 4,
                generation: None,
            })),
        ),
        (
            r#"{"Call":{"RetireClient":{"id":4,"generation":"11111111-1111-1111-1111-111111111111"}}}"#,
            Request::Call(RetireClient(Actor {
                id: 4,
                generation: Some("11111111-1111-1111-1111-111111111111".into()),
            })),
        ),
        (
            r#"{"Call":{"PermissionResult":{"id":"p","result":{"Ok":"Granted"}}}}"#,
            Request::Call(PermissionResult {
                id: "p".into(),
                result: Ok(PermissionStatus::Granted),
            }),
        ),
        (
            r#"{"Call":{"PermissionResult":{"id":"p","result":{"Ok":"Denied"}}}}"#,
            Request::Call(PermissionResult {
                id: "p".into(),
                result: Ok(PermissionStatus::Denied),
            }),
        ),
        (
            r#"{"Call":{"PermissionResult":{"id":"p","result":{"Err":"dispatch"}}}}"#,
            Request::Call(PermissionResult {
                id: "p".into(),
                result: Err("dispatch".into()),
            }),
        ),
        (
            r#"{"Call":{"Update":{"Timer":2}}}"#,
            Request::Call(Update(json!({"Timer": 2}))),
        ),
        (
            r#"{"Call":{"Pipe":{"name":"open"}}}"#,
            Request::Call(Pipe(json!({"name": "open"}))),
        ),
        (
            r#"{"Call":{"Palette":{"name":"search"}}}"#,
            Request::Call(Palette(json!({"name": "search"}))),
        ),
        (
            r#"{"Call":{"Web":{"id":31}}}"#,
            Request::Call(Web(json!({"id": 31}))),
        ),
        (
            r#"{"Call":{"Render":[24,80]}}"#,
            Request::Call(Render(24, 80)),
        ),
        (r#"{"Call":"Unload"}"#, Request::Call(Unload)),
        (r#"{"Next":{"Render":[1,1]}}"#, Request::Next(Render(1, 1))),
        (r#"{"Poll":"Tick"}"#, Request::Poll(Tick)),
        (
            r#"{"HostReply":{"Ok":{"value":42}}}"#,
            Request::HostReply(Ok(json!({"value": 42}))),
        ),
        (
            r#"{"HostReply":{"Err":"permission denied"}}"#,
            Request::HostReply(Err("permission denied".into())),
        ),
    ];
    for (payload, expected) in requests {
        let frame = legacy_frame(payload);
        let decoded: Request = Probe::input(frame.clone()).read().unwrap();
        assert_eq!(
            serde_json::to_value(decoded).unwrap(),
            serde_json::to_value(&expected).unwrap(),
            "{payload}"
        );
        assert_eq!(
            STEEL_CODEC.encode_json(&expected).unwrap(),
            frame,
            "{payload}"
        );
    }

    use super::Output;
    let text = "a".repeat(256);
    let long_payload = format!(
        r#"{{"Finished":{{"result":{{"Ok":{{"Rld0":"{text}"}}}},"output":"","logs":""}}}}"#
    );
    let responses = [
        (
            r#"{"HostCall":{"value":42}}"#,
            Response::BareHostCall(json!({"value": 42})),
        ),
        (
            r#"{"Finished":{"result":{"Err":{"setup":"resolve root","causes":["open","missing"]}},"output":"","logs":""}}"#,
            Response::Finished(Finished::empty(Arm::Err(FinishedError::setup(
                anyhow::anyhow!("missing")
                    .context("open")
                    .context("resolve root"),
            )))),
        ),
        (
            r#"{"Finished":{"result":{"Ok":"Ready"},"output":"","logs":""}}"#,
            Response::Finished(Finished::empty(Arm::Ok(Output::Ready))),
        ),
        (
            r#"{"Finished":{"result":{"Ok":"Unit"},"output":"","logs":""}}"#,
            Response::Finished(Finished::empty(Arm::Ok(Output::Unit))),
        ),
        (
            r#"{"Finished":{"result":{"Ok":{"Eval":["42"]}},"output":"","logs":""}}"#,
            Response::Finished(Finished::empty(Arm::Ok(Output::Eval(EvalOutput {
                values: vec!["42".into()],
                output: String::new(),
            })))),
        ),
        (
            r#"{"Finished":{"result":{"Ok":{"Value":{"a":1}}},"output":"","logs":""}}"#,
            Response::Finished(Finished::empty(Arm::Ok(Output::Value(json!({"a": 1}))))),
        ),
        (
            r#"{"Finished":{"result":{"Ok":{"Lifecycle":{"render_requested":true,"loaded":false}}},"output":"","logs":""}}"#,
            Response::Finished(Finished::empty(Arm::Ok(Output::Lifecycle(
                LifecycleResult {
                    render_requested: true,
                    ..Default::default()
                },
            )))),
        ),
        (
            r#"{"Finished":{"result":{"Ok":{"Lifecycle":{"render_requested":false,"loaded":true,"unloaded":true}}},"output":"","logs":""}}"#,
            Response::Finished(Finished::empty(Arm::Ok(Output::Lifecycle(
                LifecycleResult {
                    loaded: true,
                    unloaded: Some(true),
                    ..Default::default()
                },
            )))),
        ),
        (
            r#"{"Finished":{"result":{"Err":"operation failed"},"output":"","logs":""}}"#,
            Response::Finished(Finished::empty(Arm::Err(FinishedError::Message(
                "operation failed".into(),
            )))),
        ),
        (
            long_payload.as_str(),
            Response::Finished(Finished::empty(Arm::Ok(Output::RenderBeforeLoad(text)))),
        ),
    ];
    assert_eq!(&legacy_frame(&long_payload)[..4], &[0, 0, 0x01, 0x40]);
    for (payload, value) in responses {
        let probe = Probe::default();
        let frame = legacy_frame(payload);
        probe.write(&value).unwrap();
        assert_eq!(*probe.output.lock().unwrap(), frame, "{payload}");
        assert_eq!(*probe.flushes.lock().unwrap(), 1);
        assert_eq!(
            probe.stage_frame(Phase::Finished, &value).unwrap(),
            frame,
            "{payload}"
        );
        let decoded: Response = Probe::input(frame).read().unwrap();
        assert_eq!(
            serde_json::to_value(decoded).unwrap(),
            serde_json::to_value(value).unwrap(),
            "{payload}"
        );
    }

    for initial_render in [false, true] {
        let configuration = json!({"initial_render":!initial_render,"configuration":"unchanged"});
        let size = serde_json::to_vec(&configuration).unwrap().len();
        let load = super::Load {
            configuration: configuration.clone(),
            initial_render,
        };
        let frame = STEEL_CODEC
            .encode_json(&Request::Call(load.into()))
            .unwrap();
        assert_eq!(frame.len(), 4 + 18 + size);
        assert_eq!(frame[..4], ((size + 18) as u32).to_be_bytes());
        let decoded: Request = Probe::input(frame).read().unwrap();
        let (flag, value) = match decoded {
            Request::Call(Load(c)) => (false, c),
            Request::Call(LoadWithRender(c)) => (true, c),
            _ => panic!("wrong load tag"),
        };
        assert_eq!(flag, initial_render);
        assert_eq!(value, configuration);
        let pane = Request::Call(Invoke("yinz-pane-declared?".into(), vec![configuration]));
        let frame = STEEL_CODEC.encode_json(&pane).unwrap();
        assert_eq!(frame.len(), 4 + 46 + size);
        assert_eq!(frame[..4], ((size + 46) as u32).to_be_bytes());
    }

    let legacy = r#"{"Finished":{"Ok":{"Text":""}}}"#;
    assert_eq!(legacy.len(), 31);
    assert_eq!(
        STEEL_CODEC
            .encode_json(&json!({"Finished":{"Ok":{"Text":""}}}))
            .unwrap(),
        legacy_frame(legacy)
    );
    for (loaded, empty) in [
        (false, r#"{"Finished":{"Ok":{"Rld0":""}}}"#),
        (true, r#"{"Finished":{"Ok":{"Rld1":""}}}"#),
    ] {
        assert_eq!(empty.len(), 31);
        for text in ["", "\0\n\""] {
            let result = || LifecycleResult {
                loaded,
                frame: Some(text.into()),
                ..Default::default()
            };
            let rendered = Output::render(result()).unwrap();
            if text.is_empty() {
                assert_eq!(
                    STEEL_CODEC
                        .encode_json(&json!({"Finished":{"Ok":&rendered}}))
                        .unwrap(),
                    legacy_frame(empty)
                );
            }
            let response = Response::Finished(Finished::empty(Arm::Ok(rendered)));
            let frame = STEEL_CODEC.encode_json(&response).unwrap();
            let Response::Finished(Finished {
                result: Arm::Ok(output),
                ..
            }) = Probe::input(frame).read().unwrap()
            else {
                panic!("missing render")
            };
            assert_eq!(output.into_render().unwrap(), result());
            let compact = Arm::Ok(Output::render(result()).unwrap())
                .compact()
                .unwrap();
            let encoded = serde_json::to_vec(&compact).unwrap();
            let decoded: Arm = serde_json::from_slice(&encoded).unwrap();
            let Arm::Ok(output) = decoded.decode(MAX_EVAL_BYTES).unwrap() else {
                panic!("missing compact render");
            };
            assert_eq!(output.into_render().unwrap(), result());
            assert!(Output::Lifecycle(result()).into_render().is_err());
        }
    }
    assert!(Output::render(LifecycleResult::default()).is_err());
    assert!(Output::Lifecycle(LifecycleResult::default())
        .into_lifecycle(true)
        .is_err());
    assert!(Output::Lifecycle(LifecycleResult {
        unloaded: Some(false),
        ..Default::default()
    })
    .into_lifecycle(false)
    .is_err());
    assert!(Output::RenderLoaded(String::new())
        .into_lifecycle(false)
        .is_err());
    assert!(Output::Unit.into_render().is_err());
    assert!(Output::render(LifecycleResult {
        render_requested: true,
        frame: Some(String::new()),
        ..Default::default()
    })
    .is_err());

    let good = legacy_frame(r#"{"Poll":"Tick"}"#);
    let probe = Probe::input([&[0; 4][..], &good].concat());
    let error = probe.read::<Request>().err().unwrap();
    assert_eq!(error.to_string(), "decode Steel worker frame");
    assert!(error.downcast_ref::<serde_json::Error>().unwrap().is_eof());
    assert_eq!(*probe.reads.lock().unwrap(), [4]);
    assert!(probe.reservations.lock().unwrap().is_empty());
    assert!(matches!(probe.read().unwrap(), Request::Poll(Tick)));

    let probe = Probe::input([legacy_frame("{"), good.clone()].concat());
    assert!(probe.read::<Request>().is_err());
    assert!(matches!(probe.read().unwrap(), Request::Poll(Tick)));
    for (bytes, context) in [
        (&good[..3], "read Steel worker frame length"),
        (&good[..good.len() - 1], "read Steel worker frame"),
    ] {
        let error = Probe::input(bytes.to_vec())
            .read::<Request>()
            .err()
            .unwrap();
        assert_eq!(error.to_string(), context);
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}

#[test]
fn steel_header_boundary_excludes_prefix_and_rejects_before_body() {
    let size = STEEL_CODEC.decode_header([0x06, 0, 0, 0]).unwrap();
    assert_eq!(size.payload_len(), 100_663_296);
    assert_eq!(size.frame_len(), 100_663_300);
    let exact = Probe {
        reserve_fault: true,
        ..Probe::input(vec![0x06, 0, 0, 0])
    };
    assert_reserve(&exact.read::<Request>().err().unwrap(), Phase::Call);
    assert_eq!(*exact.reservations.lock().unwrap(), [100_663_296]);
    assert_eq!(*exact.reads.lock().unwrap(), [4]);

    let over = Probe {
        reserve_fault: true,
        ..Probe::input(vec![0x06, 0, 0, 1])
    };
    let error = over.read::<Request>().err().unwrap();
    assert_eq!(error.to_string(), "Steel worker frame exceeds 96 MiB");
    assert!(matches!(
        error.downcast_ref::<SteelFrameLimit>().unwrap().0,
        FrameError::PayloadTooLarge {
            max_payload_len: 100_663_296
        }
    ));
    assert_eq!(over.input.lock().unwrap().position(), 4);
    assert!(over.reservations.lock().unwrap().is_empty());
    assert_eq!(*over.reads.lock().unwrap(), [4]);

    let tiny = Probe::input(legacy_frame("42"));
    assert_eq!(tiny.read::<u32>().unwrap(), 42);
    assert_eq!(*tiny.reservations.lock().unwrap(), [2]);
    assert_eq!(*tiny.reads.lock().unwrap(), [4, 2]);

    let at_limit = Probe {
        codec: Some(FrameCodec::new(2)),
        ..Probe::default()
    };
    at_limit.write(&42).unwrap();
    assert_eq!(*at_limit.output.lock().unwrap(), [0, 0, 0, 2, b'4', b'2']);
    let over_limit = Probe {
        codec: Some(FrameCodec::new(2)),
        ..Probe::default()
    };
    assert_eq!(
        format!("{:#}", over_limit.write(&420).unwrap_err()),
        "serialize Steel worker frame: Steel worker frame exceeds 96 MiB"
    );
    over_limit.assert_no_output();
}

#[test]
fn blocking_header_read_preserves_context_and_io_cause() {
    let probe = Probe {
        fault: Some(StreamFault::Header),
        ..Probe::input(legacy_frame("42"))
    };
    StreamFault::Header.assert_cause(
        &probe.read::<u32>().unwrap_err(),
        "read Steel worker frame length",
    );
    assert_eq!(*probe.reads.lock().unwrap(), [4]);
    assert!(probe.reservations.lock().unwrap().is_empty());
}

#[test]
fn blocking_body_read_preserves_context_and_io_cause() {
    let probe = Probe {
        fault: Some(StreamFault::Body),
        ..Probe::input(legacy_frame("42"))
    };
    StreamFault::Body.assert_cause(&probe.read::<u32>().unwrap_err(), "read Steel worker frame");
    assert_eq!(*probe.reads.lock().unwrap(), [4, 2]);
    assert_eq!(*probe.reservations.lock().unwrap(), [2]);
}

#[test]
fn blocking_decode_preserves_context_and_serde_cause() {
    let error = Probe::input(legacy_frame("]")).read::<u32>().unwrap_err();
    assert_eq!(error.to_string(), "decode Steel worker frame");
    let cause = error.downcast_ref::<serde_json::Error>().unwrap();
    assert_eq!(cause.classify(), serde_json::error::Category::Syntax);
    assert_eq!(cause.to_string(), "expected value at line 1 column 1");
}

#[test]
fn serialization_preserves_context_and_serde_cause() {
    struct Broken;
    impl Serialize for Broken {
        fn serialize<S: serde::Serializer>(&self, _: S) -> std::result::Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("fixture serialization failure"))
        }
    }
    let probe = Probe::default();
    let error = probe.write(&Broken).unwrap_err();
    assert_eq!(error.to_string(), "serialize Steel worker frame");
    assert_eq!(
        error
            .downcast_ref::<serde_json::Error>()
            .unwrap()
            .to_string(),
        "fixture serialization failure"
    );
    probe.assert_no_output();

    let probe = Probe {
        reserve_fault: true,
        ..Probe::default()
    };
    assert_reserve(&probe.write(&42).unwrap_err(), Phase::Ready);
    assert_eq!(*probe.reservations.lock().unwrap(), [4]);
    probe.assert_no_output();
}

#[test]
fn blocking_write_preserves_context_and_io_cause() {
    let probe = Probe {
        fault: Some(StreamFault::Write),
        ..Probe::default()
    };
    StreamFault::Write.assert_cause(&probe.write(&42).unwrap_err(), "write Steel worker frame");
    assert_eq!(*probe.writes.lock().unwrap(), 1);
    assert_eq!(*probe.flushes.lock().unwrap(), 0);
}

#[test]
fn blocking_flush_preserves_context_and_io_cause() {
    let probe = Probe {
        fault: Some(StreamFault::Flush),
        ..Probe::default()
    };
    StreamFault::Flush.assert_cause(&probe.write(&42).unwrap_err(), "flush Steel worker frame");
    assert_eq!(*probe.output.lock().unwrap(), legacy_frame("42"));
    assert_eq!(*probe.flushes.lock().unwrap(), 1);
}

#[test]
fn rejects_obsolete_pulls_and_incomplete_captures() {
    for old in [r#"{"Call":"Logs"}"#, r#"{"Call":"Output"}"#] {
        assert!(serde_json::from_str::<Request>(old).is_err());
    }
    for malformed in [
        r#"{"Finished":[{"Err":"oops"},"",""]}"#,
        r#"{"Finished":{"result":{"Err":"oops"},"output":["YQ=="],"logs":""}}"#,
        r#"{"Finished":{"Err":"oops"}}"#,
        r#"{"Finished":{"result":{"Err":{"setup":"oops","causes":[],"extra":0}},"output":"","logs":""}}"#,
        r#"{"Finished":{"result":{"Ok":{"Lifecycle":{"loaded":true}}},"output":"","logs":""}}"#,
        r#"{"Finished":{"result":{"Err":"oops"},"logs":""}}"#,
        r#"{"Finished":{"result":{"Err":"oops"},"output":""}}"#,
        r#"{"Finished":{"result":{"Err":"oops"},"output":"","logs":"","extra":0}}"#,
        r#"{"Finished":{"result":{"Err":"oops"},"output":"","logs":"","logs":""}}"#,
        r#"{"Finished":{"result":"Prefixed","output":{"$yinz-bytes":"","$yinz-bytes":""},"logs":""}}"#,
        r#"{"Prefix":{"Prefix":{"Err":"oops"}}}"#,
    ] {
        assert!(
            serde_json::from_str::<Response>(malformed).is_err(),
            "{malformed}"
        );
    }
    for data in ["??", "/w==", "YQ="] {
        assert!(Marker { data: data.into() }.decode(10).is_err());
    }
    assert!(Marker::new("界".into()).unwrap().decode(2).is_err());
    assert!(Arm::EvalLimit
        .validate(ResultKind::Render, false, MAX_EVAL_BYTES)
        .is_err());
    assert!(Arm::EvalLimit
        .validate(ResultKind::Eval, true, MAX_EVAL_BYTES)
        .is_err());
    assert!(Arm::Ok(Output::RenderBeforeLoad(String::new()))
        .validate(ResultKind::Value, true, MAX_EVAL_BYTES)
        .is_err());
    assert!(Arm::Ok(Output::Lifecycle(LifecycleResult::default()))
        .validate(ResultKind::Render, false, MAX_EVAL_BYTES)
        .is_err());
}

#[test]
fn canonical_costs_match_the_wire() {
    let mixed = "界\n\\\"\r\u{8}\u{c}\t\0\u{1f}suffix";
    assert_eq!(
        escaped(mixed),
        serde_json::to_string(mixed).unwrap().len() - 2
    );
    assert_eq!(escaped(&mixed[..3]) + escaped(&mixed[3..]), escaped(mixed));
    for text in ["", "a", "abc", mixed] {
        assert_eq!(
            marker_len(text.len()),
            serde_json::to_vec(&Marker::new(text.into()).unwrap())
                .unwrap()
                .len()
        );
    }
    let result = Arm::Ok(Output::RenderBeforeLoad(mixed.into()));
    let logs = Logs::Plain(mixed.into());
    let measured = layout(&result, 0, mixed, &logs).unwrap();
    let response = Response::Finished(Finished {
        result,
        output: Field::Plain(mixed.into()),
        logs,
    });
    assert_eq!(serde_json::to_vec(&response).unwrap().len(), measured.len);
    assert_eq!(r#"{"Prefix":{"Ok":{"Text":""}}}"#.len(), 29);
    let result = Arm::Ok(Output::Eval(EvalOutput {
        values: vec!["42".into()],
        output: String::new(),
    }));
    let logs = Logs::Plain(String::new());
    assert_eq!(
        layout(&result, MAX_FRAME - 58 - 6, "\0", &logs)
            .unwrap()
            .encoding,
        Encoding::Plain
    );
    assert_eq!(
        layout(&result, MAX_FRAME - 58 - 5, "\0", &logs)
            .unwrap()
            .encoding,
        Encoding::Limit
    );
    let opaque = json!({"$yinz-bytes":"AA==","nested":[{"CompactValueString":"xyz"}]});
    let wire = serde_json::to_vec(&Arm::Ok(Output::Value(opaque.clone()))).unwrap();
    assert!(
        matches!(serde_json::from_slice::<Arm>(&wire).unwrap(),Arm::Ok(Output::Value(v)) if v==opaque)
    );
}

#[test]
fn result_selection_preserves_both_inclusive_bounds() {
    assert_eq!(encoding(MAX_FRAME, MAX_FRAME, false), Encoding::Plain);
    assert_eq!(encoding(MAX_FRAME, MAX_FRAME, true), Encoding::Compact);
    assert_eq!(encoding(MAX_FRAME, MAX_FRAME + 1, false), Encoding::Prefix);
    assert_eq!(
        encoding(MAX_FRAME + 1, MAX_FRAME - 1, true),
        Encoding::Limit
    );
}

#[test]
fn typed_worker_ops_preserve_wire_budgets() {
    let text = "a\0\"β";
    let arg = serde_json::to_string(text).unwrap();
    for (op, function, args, body, overhead) in [
        (
            Operation::BindWorker(text.into()),
            "bind",
            vec![json!(text)],
            format!(r#"{{"BindNamedSteelWorkerToHandler":{arg}}}"#),
            43,
        ),
        (
            Operation::WorkerMessage {
                name: text.into(),
                payload: text.into(),
            },
            "message",
            vec![json!(text); 2],
            format!(r#"{{"WorkerMessage":{{"name":{arg},"payload":{arg}}}}}"#),
            47,
        ),
        (
            Operation::WorkerEvent(json!(text)),
            "event",
            vec![json!(text)],
            format!(r#"{{"DeliverEventToNamedSteelWorker":{arg}}}"#),
            44,
        ),
    ] {
        let bytes = STEEL_CODEC.encode_json(&Request::Call(op)).unwrap();
        assert_eq!(bytes, legacy_frame(&format!(r#"{{"Call":{body}}}"#)));
        assert_eq!(bytes.len(), 4 + overhead + args.len() * arg.len());
        let legacy = Request::Call(Operation::Invoke(format!("yinz-worker-{function}"), args));
        assert_eq!(bytes.len(), STEEL_CODEC.encode_json(&legacy).unwrap().len());
        let decoded: Request = STEEL_CODEC.read_json(&mut bytes.as_slice()).unwrap();
        assert_eq!(STEEL_CODEC.encode_json(&decoded).unwrap(), bytes);
    }
    for (busy, wire) in [
        (
            false,
            r#"{"Lifecycle":{"render_requested":false,"loaded":false}}"#,
        ),
        (
            true,
            r#"{"Lifecycle":{"render_requested":false,"loaded":false,"busy":true}}"#,
        ),
    ] {
        let result = serde_json::from_str::<Output>(wire)
            .unwrap()
            .into_lifecycle(false)
            .unwrap();
        assert_eq!(result.busy, busy);
        assert_eq!(
            serde_json::to_string(&Output::Lifecycle(result)).unwrap(),
            wire
        );
    }
    assert!(Output::Value(json!(true)).into_lifecycle(false).is_err());
    let frame = || LifecycleResult {
        busy: true,
        frame: Some("".into()),
        ..Default::default()
    };
    assert!(Output::Lifecycle(frame()).into_lifecycle(false).is_err());
    assert!(Output::render(frame()).is_err());
    for (s, n) in [("", 34), ("\0", 40)] {
        let reply = LegacyReply::Finished(Arm::Ok(Output::Value(json!([s]))));
        assert_eq!(STEEL_CODEC.encode_json(&reply).unwrap().len(), 4 + n);
    }
}

#[test]
fn hostcall_payload_accounting() {
    let command =
        json!({"Write":{"$yinz-bytes":"AID/"},"context":{"k\"\\\n":{"$yinz-bytes":"opaque"}}});
    let q = command.to_string().len();
    let bare = Response::BareHostCall(command.clone());
    let encoded = STEEL_CODEC.encode_json(&bare).unwrap();
    assert_eq!(
        encoded,
        legacy_frame(&format!(r#"{{"HostCall":{command}}}"#))
    );
    assert_eq!(encoded.len() - 4, 13 + q);
    let decoded: Response = STEEL_CODEC.read_json(&mut Cursor::new(encoded)).unwrap();
    assert!(matches!(decoded, Response::BareHostCall(c) if c == command));
    assert_eq!(MAX_FRAME, 100_663_296);
    let boundary = |overhead| {
        let available = 100_663_296usize - overhead;
        assert_eq!(
            STEEL_CODEC
                .checked_size(overhead + available)
                .unwrap()
                .frame_len(),
            100_663_300
        );
        assert!(matches!(
            STEEL_CODEC.checked_size(overhead + available + 1),
            Err(FrameError::PayloadTooLarge { .. })
        ));
        available
    };
    boundary(13);
    for actor in [
        None,
        Some(Actor {
            id: 0,
            generation: None,
        }),
        Some(Actor {
            id: u32::MAX,
            generation: None,
        }),
        Some(Actor {
            id: 9,
            generation: Some("e28a2613-873e-4ec0-97c9-03904a897cf0".into()),
        }),
        Some(Actor {
            id: 1,
            generation: Some("a\\\"\n".into()),
        }),
    ] {
        for permission_id in [None, Some("id\"\\\n".to_owned())] {
            let i = json!(actor.as_ref().map(|a| a.id)).to_string().len();
            let p = json!(permission_id).to_string().len();
            let g = actor
                .as_ref()
                .and_then(|a| a.generation.as_ref())
                .map(|g| json!(g).to_string().len());
            // Outer tag and two maps, three key/value separators, two commas.
            let old =
                13 + (2 + 14 + 3) + (2 + 6 + 7 + 13 + 3 * 3 + 2) + i + p + g.map_or(0, |n| 14 + n);
            let physical = 44
                + p
                + match (&actor, g) {
                    (None, _) => 4,
                    (Some(_), None) => 25 + i,
                    (Some(_), Some(n)) => 21 + i + n,
                };
            assert!(boundary(old) < boundary(physical));
            let limit = old + q;
            let call = Response::HostCall {
                actor: actor.clone(),
                permission_id: permission_id.clone(),
                command: command.clone(),
            };
            assert_eq!(
                scoped_payload_len(actor.as_ref(), &permission_id, &command).unwrap(),
                limit
            );
            call.check_callback(&FrameCodec::new(limit)).unwrap();
            assert!(matches!(
                call.check_callback(&FrameCodec::new(limit - 1)),
                Err(FrameError::PayloadTooLarge { .. })
            ));
            let bytes = FrameCodec::new(limit - 1).encode_json(&call).unwrap();
            assert_eq!(bytes.len() - 4, physical + q);
            assert_eq!(bytes[..4], ((physical + q) as u32).to_be_bytes());
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes[4..]).unwrap(),
                json!({"H":{"actor":actor, "permission_id":permission_id, "command":command}})
            );
            let decoded: Response = STEEL_CODEC.read_json(&mut Cursor::new(bytes)).unwrap();
            assert!(
                matches!(decoded,Response::HostCall{actor:a,permission_id:id,command:c} if a==actor && id==permission_id && c==command)
            );
        }
    }
}

#[test]
fn describe_request_envelopes() {
    let config = json!({"x":"é\n"});
    for (op, wire) in [
        (
            Operation::Describe {
                configuration: config.clone(),
            },
            r#"{"Call":{"DescribePaneV1":{"configuration":{"x":"é\n"}}}}"#,
        ),
        (
            Operation::Invoke("yinz-pane-declared?".into(), vec![config.clone()]),
            r#"{"Call":{"Invoke":["yinz-pane-declared?",[{"x":"é\n"}]]}}"#,
        ),
        (Operation::DescribeNames, r#"{"Call":"DescribeNames"}"#),
        (
            Operation::Invoke("yinz-worker-names".into(), vec![]),
            r#"{"Call":{"Invoke":["yinz-worker-names",[]]}}"#,
        ),
    ] {
        if wire.contains("\"x\"") {
            assert_eq!(wire.len(), 46 + serde_json::to_vec(&config).unwrap().len());
        }
        let bytes = STEEL_CODEC.encode_json(&Request::Call(op)).unwrap();
        assert_eq!(bytes, legacy_frame(wire));
        let decoded: Request = STEEL_CODEC.read_json(&mut Cursor::new(bytes)).unwrap();
        let Request::Call(ref op) = decoded else {
            panic!()
        };
        assert_eq!(op.kind(), ResultKind::Value);
        assert_eq!(serde_json::to_string(&decoded).unwrap(), wire);
    }
}

pub(in crate::worker) fn encoded_size(value: &impl serde::Serialize) -> usize {
    struct Size(usize);
    impl io::Write for Size {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut size = Size(0);
    serde_json::to_writer(&mut size, value).unwrap();
    size.0
}

pub(in crate::worker) fn legacy_size(value: &Value) -> usize {
    r#"{"Finished":{"Ok":{"Value":}}}"#.len() + encoded_size(value)
}

#[test]
fn describe_legacy_value_accounting() {
    let check = |value: Value, expected, encoding| {
        assert_eq!(legacy_size(&value), expected);
        let arm = Arm::Ok(Output::Value(value));
        for op in [
            Operation::Describe {
                configuration: json!({}),
            },
            Operation::DescribeNames,
        ] {
            arm.validate(op.kind(), false, MAX_EVAL_BYTES).unwrap();
        }
        let layout = layout(&arm, 0, "out", &Logs::Plain("log".into())).unwrap();
        assert_eq!(layout.legacy, expected);
        assert_eq!(layout.encoding, encoding);
    };
    for value in [
        Value::Null,
        json!(false),
        json!(true),
        json!(-42),
        json!(u64::MAX),
        json!(3.5),
        json!(""),
        json!("é\n\\\"\u{1b}"),
        json!([]),
        json!(["é", "b"]),
        json!([0, 255]),
        json!([null, true, ["x"]]),
        json!({"a\n\"":{"$yinz-bytes":"AA=="}}),
    ] {
        let legacy = format!(r#"{{"Finished":{{"Ok":{{"Value":{value}}}}}}}"#);
        assert_eq!(
            STEEL_CODEC
                .encode_json(&LegacyReply::Finished(Arm::Ok(Output::Value(
                    value.clone()
                ))))
                .unwrap(),
            legacy_frame(&legacy)
        );
        check(value, legacy.len(), Encoding::Plain);
    }
    let cap = 100_663_296;
    // Each original reply can fill the frame, even if a combined report could not.
    let mut admitted = vec![];
    for shape in 0..4 {
        let wrap = |s: String| match shape {
            0 => Value::String(s),
            1 => json!([s]),
            2 => json!([{"k\n":[{"$yinz-bytes":s}]}]),
            _ => json!(["", false, s]),
        };
        let remaining = cap - legacy_size(&wrap(String::new()));
        for extra in 0..=1 {
            let leaf = "\x1b".repeat(remaining / 6) + &"x".repeat(remaining % 6 + extra);
            let expected = if extra == 1 {
                Encoding::Limit
            } else if shape == 0 {
                Encoding::Compact
            } else {
                Encoding::Prefix
            };
            let value = wrap(leaf);
            if extra == 0 {
                admitted.push(legacy_size(&value));
                if shape == 3 {
                    let cause = serde_json::from_value::<Vec<String>>(value.clone()).unwrap_err();
                    assert_eq!(
                        cause.to_string(),
                        serde_json::from_value::<Vec<String>>(json!(["", false]))
                            .unwrap_err()
                            .to_string()
                    );
                }
            }
            check(value, cap + extra, expected);
        }
    }
    // Replacing a standalone Value by [pane, names] adds three array
    // delimiters and removes one envelope. Both combinations must overflow.
    for pane in [admitted[0], legacy_size(&json!(true))] {
        assert!(pane + admitted[1] + 3 - r#"{"Finished":{"Ok":{"Value":}}}"#.len() > MAX_FRAME);
    }
}

// Historical producer observations from #394, 70ea3ee0c36b7df203a3aae5d9625c7e8922eb72.
// Measure the producer's projection with small samples. The bridge charges UTF-8
// bytes, but the frame charges JSON escapes. Neither list has a fixed row count.
fn update_list_size(value: Value, tag: &str, overhead: usize) -> usize {
    let rows = &value[tag];
    assert!(rows.is_array());
    let list = serde_json::to_vec(rows).unwrap().len();

    // Even combining the event discriminator and a packed attachment into
    // one string under Call needs 43 bytes outside the unmodified list.
    let mut actor = [1; 20];
    actor[..4].copy_from_slice(&2_u32.to_be_bytes());
    let encoded = crate::binary::encode(&actor).unwrap();
    let packed = encoded[crate::binary::MARKER].as_str().unwrap();
    let tuple = json!({"Call": [format!("X{packed}"), rows]});
    let candidate = STEEL_CODEC.encode_json(&tuple).unwrap();
    assert_eq!(candidate.len(), 4 + 43 + list);

    let call = Request::Call(Operation::Update(value));
    let frame = STEEL_CODEC.encode_json(&call).unwrap();
    assert_eq!(frame.len(), 4 + overhead + list);
    frame.len() - 4
}

#[test]
fn initial_keybinds_can_fill_the_entire_update_budget() {
    use yinz_types::data::{Event, InputMode};
    use yinz_types::input::{actions::Action, keybinds::Keybinds};

    let measure = |chars: &str| {
        let mut bindings = Keybinds::default();
        bindings.get_input_mode_mut(&InputMode::Normal).insert(
            "a".parse().unwrap(),
            vec![Action::WriteChars {
                chars: chars.into(),
            }],
        );
        let event = Event::InitialKeybinds(bindings.to_keybinds_vec());
        let value = yinz_plugin_protocol::encode_event(&event).unwrap();
        update_list_size(value, "InitialKeybinds", 40)
    };
    let fixed = measure("");
    assert_eq!(fixed, 131);
    assert_eq!(measure("\\a"), fixed + 3);
    let escapes = 50_331_582;
    let payload = fixed + 2 * escapes + 1;
    assert!(escapes + 1 + fixed < crate::bridge::MAX_INPUT_BYTES);
    assert_eq!(payload, MAX_FRAME);
    assert!(STEEL_CODEC.checked_size(payload).is_ok());
    assert!(STEEL_CODEC.checked_size(payload + 1).is_err());
}

#[test]
fn folder_listing_can_fill_the_entire_update_budget() {
    use yinz_types::data::{Event, FileMetadata};

    // ScanHostFolder returns every entry with the same directory prefix.
    // Backslashes are ordinary filename bytes on Unix, escaped once in JSON.
    let prefix = format!("/host/{}", format!("{}/", "\\".repeat(200)).repeat(10));
    let entry = |name: &str| {
        let metadata = FileMetadata {
            is_file: true,
            ..FileMetadata::default()
        };
        (PathBuf::from(format!("{prefix}{name}")), Some(metadata))
    };
    let event = Event::FileSystemUpdate(vec![entry("00000"), entry("00001a")]);
    let value = yinz_plugin_protocol::encode_event(&event).unwrap();
    let rows = &value["FileSystemUpdate"];
    let row = serde_json::to_vec(&rows[0]).unwrap().len();
    assert_eq!(row, 4084);
    assert_eq!(serde_json::to_vec(&rows[1]).unwrap().len(), row + 1);
    let sample = update_list_size(value, "FileSystemUpdate", 41);
    assert_eq!(sample, 41 + 2 + row + 1 + (row + 1));

    // Five decimal digits give distinct names. Add one letter to 684 names.
    let count = 24_642;
    let payload = 41 + 2 + count * row + (count - 1) + 684;
    let keys = "is_dir".len() + "is_file".len() + "is_symlink".len() + "len".len();
    let text = "FileSystemUpdate".len() + count * (prefix.len() + 5 + keys) + 684;
    assert!(text < crate::bridge::MAX_INPUT_BYTES);
    assert_eq!(payload, MAX_FRAME);
    assert!(STEEL_CODEC.checked_size(payload).is_ok());
    assert!(STEEL_CODEC.checked_size(payload + 1).is_err());
}

fn boundary(base: usize, escapes: usize, stride: usize, ordinary: usize) {
    let n = base
        .checked_add(escapes.checked_mul(stride).unwrap())
        .unwrap()
        .checked_add(ordinary)
        .unwrap();
    assert_eq!(n, 100_663_296);
    assert_eq!(
        STEEL_CODEC.checked_size(n).unwrap().frame_len(),
        100_663_300
    );
    assert!(STEEL_CODEC.checked_size(n + 1).is_err());
}

#[test]
fn actor_call_legacy_matrix() {
    // Literal JSON and independently counted field sizes. The last two flags
    // indicate fresh and restore eligibility for Next.
    for (op, base, fields, enter, restore) in [
        (r#"{"Load":"\u001bx"}"#, 18, 9, true, false),
        (r#"{"Ldr1":"\u001bx"}"#, 18, 9, true, false),
        (r#"{"Update":"\u001bx"}"#, 20, 9, true, false),
        (r#"{"Pipe":"\u001bx"}"#, 18, 9, true, false),
        (r#"{"Palette":"\u001bx"}"#, 21, 9, true, false),
        (r#"{"Web":"\u001bx"}"#, 17, 9, true, false),
        (r#"{"Render":[24,100]}"#, 23, 2 + 3, true, false),
        (
            r#"{"BindNamedSteelWorkerToHandler":"w"}"#,
            43,
            3,
            false,
            false,
        ),
        (
            r#"{"WorkerMessage":{"name":"w","payload":"\u001bx"}}"#,
            47,
            3 + 9,
            true,
            false,
        ),
        (
            r#"{"DeliverEventToNamedSteelWorker":"\u001bx"}"#,
            44,
            9,
            true,
            false,
        ),
        (
            r#"{"PermissionResult":{"id":"p","result":{"Ok":"Granted"}}}"#,
            47,
            3 + 16,
            true,
            true,
        ),
        (
            r#"{"PermissionResult":{"id":"p","result":{"Ok":"Denied"}}}"#,
            47,
            3 + 15,
            true,
            true,
        ),
        (
            r#"{"PermissionResult":{"id":"p","result":{"Err":"\u001bx"}}}"#,
            47,
            3 + 17,
            true,
            true,
        ),
        (
            r#"{"RetireClient":{"id":4,"generation":null}}"#,
            47,
            1 + 4,
            false,
            false,
        ),
        (
            r#"{"RetireClient":{"id":4,"generation":"11111111-1111-1111-1111-111111111111"}}"#,
            47,
            1 + 38,
            false,
            false,
        ),
        (r#""Tick""#, 15, 0, true, true),
        (r#""Unload""#, 17, 0, true, false),
        (r#""Cancel""#, 17, 0, false, true),
        (r#""UnloadStatus""#, 23, 0, false, false),
        (
            r#"{"Eval":{"source":"42","path":null,"root":null}}"#,
            45,
            4 + 4 + 4,
            true,
            false,
        ),
        (
            r#"{"Eval":{"source":"42","path":"a","root":{"entry":"a","repository_root":null,"location":{"File":"a"}}}}"#,
            45,
            4 + 3 + r#"{"entry":"a","repository_root":null,"location":{"File":"a"}}"#.len(),
            false,
            false,
        ),
        (
            r#"{"Metadata":{"binary":"a","session":null,"incarnation":null}}"#,
            22,
            r#"{"binary":"a","session":null,"incarnation":null}"#.len(),
            false,
            false,
        ),
        (r#"{"Value":"x"}"#, 19, 3, false, false),
        (
            r#"{"DescribePaneV1":{"configuration":{}}}"#,
            46,
            2,
            false,
            false,
        ),
        (r#""DescribeNames""#, 24, 0, false, false),
        (r#"{"Invoke":["x",["\u001bx"]]}"#, 23, 3 + 11, false, false),
        (
            r#"{"Invoke":["yinz-async-enter",[1]]}"#,
            43,
            1,
            false,
            false,
        ),
        (
            r#"{"Invoke":["yinz-pane-declared?",[{}]]}"#,
            46,
            2,
            false,
            false,
        ),
        (
            r#"{"Invoke":["yinz-worker-names",[]]}"#,
            44,
            0,
            false,
            false,
        ),
    ] {
        for phase in ["Call", "Next", "Poll"] {
            let literal = format!(r#"{{"{phase}":{op}}}"#);
            let req: Request = serde_json::from_str(&literal).unwrap();
            let frame = STEEL_CODEC.encode_json(&req).unwrap();
            assert_eq!(frame, legacy_frame(&literal));
            assert_eq!(literal.len(), 9 + op.len());
            assert_eq!(literal.len(), base + fields, "{op}");
            // Each additional ASCII byte inside a variable string costs one.
            // For fixed/producer-bounded envelopes this tests only the codec.
            let room = MAX_FRAME.checked_sub(base + fields).unwrap();
            boundary(base + fields, room / 6, 6, room % 6);
            let tick = op == r#""Tick""#;
            for generation in [None, Some(uuid::Uuid::nil().to_string())] {
                let actor = Actor {
                    id: u32::MAX,
                    generation,
                };
                assert_eq!(
                    Entry::Enter(actor.clone())
                        .encode(&req, frame.len())
                        .is_ok(),
                    enter && phase != "Poll"
                );
                assert_eq!(
                    Entry::Restore(actor).encode(&req, frame.len()).is_ok(),
                    restore && (phase == "Next" || tick)
                );
            }
        }
    }
    assert_eq!(crate::MAX_SOURCE_BYTES, 8 * 1024 * 1024);
    assert_eq!(MAX_WORKER_NAME_BYTES, 128);
    assert!(23 + 2 * usize::MAX.to_string().len() < MAX_FRAME);
}

#[test]
fn actor_call_producer_edges() {
    use yinz_types::{
        data::{Event, HttpVerb, PaneId, PipeMessage, PipeSource, PluginCommand},
        internal_ids::PluginId,
    };
    let measure = |op| STEEL_CODEC.encode_json(&Request::Call(op)).unwrap().len() - 4;
    let body = 4 * (64usize * 1024 * 1024).div_ceil(3);
    assert_eq!(body, 89_478_488);
    for (text, delta) in [("", 0), ("\x1bx", 7)] {
        let config = json!({"x":text});
        assert_eq!(measure(Operation::Load(config.clone())), 26 + delta);
        assert_eq!(
            measure(Operation::LoadWithRender(config.clone())),
            26 + delta
        );
        assert_eq!(
            measure(Operation::Describe {
                configuration: config.clone()
            }),
            54 + delta
        );
        assert_eq!(
            measure(Operation::Invoke(
                "yinz-pane-declared?".into(),
                vec![config]
            )),
            54 + delta
        );
        let mut pipe = PipeMessage::new(PipeSource::Keybind, "x", &Some(text.into()), &None, false);
        assert_eq!(measure(Operation::Pipe(json!(pipe))), 106 + delta);
        for source in [
            PipeSource::Cli("cli".into()),
            PipeSource::Plugin(PluginId::new(7)),
        ] {
            pipe.source = source;
            pipe.payload = None;
            pipe.args.insert("arg".into(), text.into());
            pipe.is_private = true;
            pipe.pane_id = Some(PaneId::Plugin(PluginId::new(9)));
            assert_eq!(
                measure(Operation::Pipe(json!(pipe))),
                18 + serde_json::to_vec(&pipe).unwrap().len()
            );
        }
        let context = std::collections::BTreeMap::from([("k".into(), text.into())]);
        for (event, base) in [
            (Event::PastedText(text.into()), 37),
            (
                Event::WebRequestResult(200, Default::default(), vec![], context.clone()),
                77,
            ),
        ] {
            let v = yinz_plugin_protocol::encode_event(&event).unwrap();
            assert_eq!(measure(Operation::Update(v.clone())), base + delta);
            assert_eq!(measure(Operation::WorkerEvent(v)), base + delta + 24);
        }
        let cmd = json!(PluginCommand::WebRequest(
            "http://localhost/".into(),
            HttpVerb::Get,
            Default::default(),
            vec![],
            context,
            None,
            None
        ));
        let actor = Actor {
            id: u32::MAX,
            generation: Some(uuid::Uuid::nil().to_string()),
        };
        let scoped = scoped_payload_len(Some(&actor), &None, &cmd).unwrap();
        assert!(scoped + 6 * 1_864_121 + 5 < MAX_FRAME);
        // Even charging six bytes per UTF-16 unit, including all small
        // envelope punctuation, this outbound context fits the command gate.
        assert!(6 * (scoped + 1_864_121 + 5) < crate::bridge::MAX_INPUT_BYTES);
    }
    for (base, q, r) in [
        (26, 16_777_211, 4),
        (54, 16_777_207, 0),
        (106, 16_777_198, 2),
        (37, 16_777_209, 5),
        (61, 16_777_205, 5),
        (77 + body, 1_864_121, 5),
        (101 + body, 1_864_117, 5),
    ] {
        boundary(base, q, 6, r);
    }
    boundary(131 + 24, 50_331_570, 2, 1);
    boundary(41 + 24 + 2 + 24_641, 24_642, 4084, 660);
}

#[test]
fn actor_call_header() {
    assert_eq!(u32::from_be_bytes(*b"YZA1"), 1_499_087_153);
    let req = Request::Next(Operation::Tick);
    let frame = legacy_frame(r#"{"Next":"Tick"}"#);
    for (id, generation, bytes) in [
        (0, None, [0; 16]),
        (u32::MAX, None, [0; 16]),
        (7, Some(uuid::Uuid::nil().to_string()), [0; 16]),
        (
            7,
            Some("ffffffff-ffff-ffff-ffff-ffffffffffff".into()),
            [255; 16],
        ),
    ] {
        let actor = Actor { id, generation };
        for (mode, entry) in [
            (1, Entry::Enter(actor.clone())),
            (3, Entry::Restore(actor.clone())),
        ] {
            let tag = mode + u8::from(actor.generation.is_some());
            let expected = [b"YZA1".as_slice(), &[tag], &id.to_be_bytes(), &bytes].concat();
            let header = entry.encode(&req, 100_663_300).unwrap();
            assert_eq!(header.as_slice(), expected);
            assert_eq!(header.len() + 100_663_300, 100_663_325);
            assert!(entry.encode(&req, 100_663_301).is_err());
            let wire = [expected, frame.clone()].concat();
            let (actual, inner) = Probe::input(wire.clone()).read_outer().unwrap();
            assert_eq!(actual, Some(entry));
            assert_eq!(STEEL_CODEC.encode_json(&inner).unwrap(), frame);
            for end in 0..wire.len() {
                assert!(Probe::input(wire[..end].to_vec()).read_outer().is_err());
            }
        }
    }
    let mut valid = [b"YZA1".as_slice(), &[1], &[0; 20], &[6, 0, 0, 1]].concat();
    for (index, byte) in [(4, 0), (4, 5), (9, 1), (24, 1), (4, 1)] {
        let mut bad = valid.clone();
        bad[index] = byte;
        let probe = Probe::input(bad);
        assert!(probe.read_outer().is_err());
        assert!(probe.reservations.lock().unwrap().is_empty());
    }
    valid[25..].copy_from_slice(b"YZA1");
    assert!(Probe::input(valid.clone()).read_outer().is_err());
    assert!(Probe::input(valid).read::<Request>().is_err());
}

#[test]
fn actor_call_entry_result_layout() {
    let plain = Arm::Ent("é\n".into());
    let logs = Logs::Plain("log".into());
    let cost = layout(&plain, 0, "display", &logs).unwrap();
    let old = layout(
        &Arm::Err(FinishedError::Message("é\n".into())),
        0,
        "display",
        &logs,
    )
    .unwrap();
    assert_eq!((cost.len, cost.legacy), (old.len, old.legacy));
    assert_eq!(cost.encoding, Encoding::Plain);
    assert_eq!(serde_json::to_string(&plain).unwrap(), r#"{"Ent":"é\n"}"#);
    let compact = plain.compact().unwrap();
    assert!(matches!(compact.decode(MAX_EVAL_BYTES).unwrap(),Arm::Ent(v) if v=="é\n"));
    assert!(serde_json::from_str::<Arm>(r#"{"Ent":{"setup":"x","causes":[]}}"#).is_err());
    assert!(
        serde_json::from_str::<Arm>(r#"{"CompactEnt":{"$yinz-bytes":"!"}}"#)
            .unwrap()
            .decode(MAX_EVAL_BYTES)
            .is_err()
    );
    assert_eq!(encoding(MAX_FRAME, MAX_FRAME + 1, true), Encoding::Prefix);
    assert_eq!(encoding(MAX_FRAME + 1, 1, true), Encoding::Limit);
    boundary(30, MAX_FRAME - 30, 1, 0);
}

#[test]
fn v1_all_projection_bounds_and_one_over() {
    use super::super::compat::{control, Native};
    assert_eq!(MAX_FRAME, 100_663_296);
    let id = u64::MAX;
    assert_eq!(
        control(id, 0),
        [b'Y', b'Z', b'C', b'1', 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0, 0, 0, 0, 0]
    );
    let value = json!("a\nλ");
    let cost = json_len(&value).unwrap();
    let projections = [
        (
            json_len(&Request::Call(Operation::Load(value.clone()))).unwrap(),
            18,
        ),
        (
            json_len(&Request::Next(Operation::LoadWithRender(value.clone()))).unwrap(),
            18,
        ),
        (
            json_len(&Request::Call(Operation::Pipe(value.clone()))).unwrap(),
            18,
        ),
        (
            json_len(&Request::Call(Operation::Update(value.clone()))).unwrap(),
            20,
        ),
        (
            json_len(&Request::Call(Operation::WorkerEvent(value.clone()))).unwrap(),
            44,
        ),
        (
            json_len(&Request::Call(Operation::Describe {
                configuration: value.clone(),
            }))
            .unwrap(),
            46,
        ),
        (json_len(&Native::HostCall(value.clone())).unwrap(), 13),
        (json_len(&Request::HostReply(Ok(value))).unwrap(), 21),
    ];
    for (sample, overhead) in projections {
        assert_eq!(sample - cost, overhead);
        let payload = sample - cost + (100_663_296 - overhead);
        assert!(STEEL_CODEC.checked_size(payload).is_ok());
        assert!(STEEL_CODEC.checked_size(payload + 1).is_err());
        assert_eq!(payload + 4 + 20 + 25, 100_663_345);
    }
}

#[test]
fn v1_grouped_capture_and_pair_matrix() {
    use super::super::compat::Limits;
    let limits = Limits::REDUCED;
    let logs = Logs::Plain("l".repeat(256));
    for (bytes, encoding) in [
        (100, Encoding::Plain),
        (8161, Encoding::Prefix),
        (8162, Encoding::Limit),
    ] {
        let arm = Arm::Ok(Output::RenderLoaded("x".repeat(bytes)));
        let layout = layout_with(&arm, 0, "ok", &logs, limits).unwrap();
        assert_eq!(layout.legacy, 31 + bytes);
        assert_eq!(layout.encoding, encoding);
    }
    let arm = Arm::Ok(Output::Eval(crate::EvalOutput {
        values: vec!["v".into()],
        output: String::new(),
    }));
    let first = layout_with(&arm, 0, "\0", &logs, limits).unwrap();
    let prior = 8192 - first.legacy;
    assert_ne!(
        layout_with(&arm, prior, "\0", &logs, limits)
            .unwrap()
            .encoding,
        Encoding::Limit
    );
    assert_eq!(
        layout_with(&arm, prior + 1, "\0", &logs, limits)
            .unwrap()
            .encoding,
        Encoding::Limit
    );
    assert!(layout_with(&arm, 0, &"x".repeat(2049), &logs, limits).is_err());
    assert!(layout_with(&arm, 0, "", &Logs::Plain("x".repeat(257)), limits).is_err());
}

#[test]
fn v1_named_init_capture_admission() {
    use yinz_plugin_protocol::v1 as v;
    let limits = v::PORTS;
    assert_eq!((limits.display, limits.log), (16 << 20, 4 << 20));
    let escaped_nul = json_len(&"\0").unwrap() - 2;
    assert_eq!(escaped_nul, 6);
    assert!(2 * escaped_nul * (9 << 20) > MAX_FRAME);
    let charge = |n: usize| 4 * n.div_ceil(3) + r#"{"base64_utf8":""}"#.len();
    let both = 2 * (charge(limits.display) + charge(limits.log));
    assert_eq!(both, 55_924_136);
    assert!(both + 2048 < MAX_FRAME);
    for (n, encoded) in [
        (0, ""),
        (1, "AA=="),
        (2, "AAA="),
        (3, "AAAA"),
        (5, "AAAAAAA="),
        (6, "AAAAAAAA"),
        (7, "AAAAAAAAAA=="),
    ] {
        assert_eq!(
            json_len(&json!({"base64_utf8":encoded})).unwrap(),
            charge(n)
        );
    }
}
