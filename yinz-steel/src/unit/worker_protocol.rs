use super::*;
use crate::ServerMetadata;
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
            let Arm::Ok(output) = decoded.decode().unwrap() else {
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
    assert!(Arm::EvalLimit.validate(ResultKind::Render, false).is_err());
    assert!(Arm::EvalLimit.validate(ResultKind::Eval, true).is_err());
    assert!(Arm::Ok(Output::RenderBeforeLoad(String::new()))
        .validate(ResultKind::Value, true)
        .is_err());
    assert!(Arm::Ok(Output::Lifecycle(LifecycleResult::default()))
        .validate(ResultKind::Render, false)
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
            arm.validate(op.kind(), false).unwrap();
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
