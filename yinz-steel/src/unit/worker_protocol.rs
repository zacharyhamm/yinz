use super::*;
use crate::{modules::ModuleSource, ServerMetadata};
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
    let requests = [
        (
            r#"{"Call":{"Eval":{"source":"(+ 1 2)","path":"main.scm","origin":"yinz-module:main.scm"}}}"#,
            Request::Call(Eval {
                source: "(+ 1 2)".into(),
                path: Some("main.scm".into()),
                origin: Some("yinz-module:main.scm".into()),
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
        (r#"{"Call":"Output"}"#, Request::Call(Output)),
        (r#"{"Call":"Logs"}"#, Request::Call(Logs)),
        (
            r#"{"HostReply":{"Ok":{"value":42}}}"#,
            Request::HostReply(Ok(json!({"value": 42}))),
        ),
        (
            r#"{"HostReply":{"Err":"permission denied"}}"#,
            Request::HostReply(Err("permission denied".into())),
        ),
        (
            r#"{"ResolverReply":{"Ok":"file:///constant.scm"}}"#,
            Request::ResolverReply(Ok("file:///constant.scm".into())),
        ),
        (
            r#"{"ResolverReply":{"Err":"unknown location"}}"#,
            Request::ResolverReply(Err("unknown location".into())),
        ),
        (
            r#"{"SourceReply":{"Ok":{"id":"yinz-module:constant.scm","source":"(provide constant)"}}}"#,
            Request::SourceReply(Ok(ModuleSource {
                id: "yinz-module:constant.scm".into(),
                source: "(provide constant)".into(),
            })),
        ),
        (
            r#"{"SourceReply":{"Err":"unknown module"}}"#,
            Request::SourceReply(Err("unknown module".into())),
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
    let long_payload = format!(r#"{{"Finished":{{"Ok":{{"Text":"{text}"}}}}}}"#);
    let responses = [
        (
            r#"{"HostCall":{"value":42}}"#,
            Response::HostCall(json!({"value": 42})),
        ),
        (
            r#"{"ResolverRequest":"./constant.scm"}"#,
            Response::ResolverRequest(Some("./constant.scm".into())),
        ),
        (
            r#"{"ResolverRequest":null}"#,
            Response::ResolverRequest(None),
        ),
        (
            r#"{"SourceRequest":{"origin":"yinz-module:main.scm","specifier":"./constant.scm"}}"#,
            Response::SourceRequest {
                origin: "yinz-module:main.scm".into(),
                specifier: "./constant.scm".into(),
            },
        ),
        (
            r#"{"Finished":{"Ok":"Ready"}}"#,
            Response::Finished(Ok(Output::Ready)),
        ),
        (
            r#"{"Finished":{"Ok":"Unit"}}"#,
            Response::Finished(Ok(Output::Unit)),
        ),
        (
            r#"{"Finished":{"Ok":{"Eval":{"values":["42"],"output":""}}}}"#,
            Response::Finished(Ok(Output::Eval(EvalOutput {
                values: vec!["42".into()],
                output: String::new(),
            }))),
        ),
        (
            r#"{"Finished":{"Ok":{"Value":{"a":1}}}}"#,
            Response::Finished(Ok(Output::Value(json!({"a": 1})))),
        ),
        (
            r#"{"Finished":{"Ok":{"Lifecycle":{"render_requested":true,"loaded":false}}}}"#,
            Response::Finished(Ok(Output::Lifecycle(LifecycleResult {
                render_requested: true,
                ..Default::default()
            }))),
        ),
        (
            r#"{"Finished":{"Ok":{"Lifecycle":{"render_requested":false,"loaded":true,"unloaded":true}}}}"#,
            Response::Finished(Ok(Output::Lifecycle(LifecycleResult {
                loaded: true,
                unloaded: Some(true),
                ..Default::default()
            }))),
        ),
        (
            r#"{"Finished":{"Err":"operation failed"}}"#,
            Response::Finished(Err("operation failed".into())),
        ),
        (
            long_payload.as_str(),
            Response::Finished(Ok(Output::Text(text))),
        ),
    ];
    assert_eq!(&legacy_frame(&long_payload)[..4], &[0, 0, 0x01, 0x1f]);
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
            .encode_json(&Response::Finished(Ok(Output::Text(String::new()))))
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
            let response = Response::Finished(Ok(Output::render(result()).unwrap()));
            let frame = STEEL_CODEC.encode_json(&response).unwrap();
            if text.is_empty() {
                assert_eq!(frame, legacy_frame(empty));
            }
            let Response::Finished(Ok(output)) = Probe::input(frame).read().unwrap() else {
                panic!("missing render")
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
    assert!(Output::Text(String::new()).into_render().is_err());
    assert!(Output::render(LifecycleResult {
        render_requested: true,
        frame: Some(String::new()),
        ..Default::default()
    })
    .is_err());

    let good = legacy_frame(r#"{"Call":"Logs"}"#);
    let probe = Probe::input([&[0; 4][..], &good].concat());
    let error = probe.read::<Request>().err().unwrap();
    assert_eq!(error.to_string(), "decode Steel worker frame");
    assert!(error.downcast_ref::<serde_json::Error>().unwrap().is_eof());
    assert_eq!(*probe.reads.lock().unwrap(), [4]);
    assert!(probe.reservations.lock().unwrap().is_empty());
    assert!(matches!(probe.read().unwrap(), Request::Call(Logs)));

    let probe = Probe::input([legacy_frame("{"), good.clone()].concat());
    assert!(probe.read::<Request>().is_err());
    assert!(matches!(probe.read().unwrap(), Request::Call(Logs)));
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
