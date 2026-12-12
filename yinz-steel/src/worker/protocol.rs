use std::{
    fmt,
    io::{Read, Write},
    path::PathBuf,
};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use yinz_plugin_protocol::frame::{FrameCodec, FrameError};
use yinz_types::data::PermissionStatus;

use super::MAX_FRAME;
use crate::EvalOutput;
use anyhow::{ensure, Context};
use yinz_types::compact_bytes;

pub use yinz_plugin_protocol::v1::Actor;

/// Only the outer, same-build worker request accepts this prelude. The inner
/// JSON frame, including its phase, still goes through the original codec.
const MAGIC: [u8; 4] = *b"YZA1";
pub(super) type Prelude = [u8; 25];
const MAX_REQUEST: usize = 25 + 4 + MAX_FRAME;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Enter(Actor),
    Restore(Actor),
}

impl Entry {
    pub(super) fn validate(&self, request: &Request) -> anyhow::Result<()> {
        use Operation::*;
        let valid = match (self, request) {
            (Self::Enter(_), Request::Call(op) | Request::Next(op)) => matches!(
                op,
                Load(_)
                    | LoadWithRender(_)
                    | Update(_)
                    | Pipe(_)
                    | Palette(_)
                    | Web(_)
                    | Render(..)
                    | Eval { root: None, .. }
                    | Unload
                    | WorkerMessage { .. }
                    | WorkerEvent(_)
                    | Tick
                    | PermissionResult { .. }
            ),
            (
                Self::Restore(_),
                Request::Call(Tick)
                | Request::Poll(Tick)
                | Request::Next(PermissionResult { .. } | Tick | Cancel),
            ) => true,
            _ => false,
        };
        ensure!(valid, "unexpected Steel actor entry");
        Ok(())
    }

    pub(super) fn encode(&self, request: &Request, frame_len: usize) -> anyhow::Result<Prelude> {
        self.validate(request)?;
        let mut bytes = [0; 25];
        ensure!(
            frame_len
                .checked_add(bytes.len())
                .is_some_and(|n| n <= MAX_REQUEST),
            "oversized Steel acting request"
        );
        bytes[..4].copy_from_slice(&MAGIC);
        let (actor, tag) = match self {
            Self::Enter(actor) => (actor, 1),
            Self::Restore(actor) => (actor, 3),
        };
        bytes[4] = tag;
        bytes[5..9].copy_from_slice(&actor.id.to_be_bytes());
        if let Some(generation) = &actor.generation {
            let uuid =
                uuid::Uuid::parse_str(generation).context("invalid Steel acting attachment")?;
            ensure!(
                uuid.to_string() == *generation,
                "noncanonical Steel acting attachment"
            );
            bytes[4] += 1;
            bytes[9..].copy_from_slice(uuid.as_bytes());
        }
        Ok(bytes)
    }

    pub(super) fn decode(bytes: [u8; 21]) -> anyhow::Result<Self> {
        let id = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
        let generation = match bytes[0] {
            1 | 3 => {
                ensure!(bytes[5..] == [0; 16], "invalid Steel actor padding");
                None
            },
            2 | 4 => Some(uuid::Uuid::from_slice(&bytes[5..])?.to_string()),
            _ => anyhow::bail!("invalid Steel actor tag"),
        };
        let actor = Actor { id, generation };
        Ok(if bytes[0] <= 2 {
            Self::Enter(actor)
        } else {
            Self::Restore(actor)
        })
    }
}

pub const MAX_WORKERS: usize = 16;
pub const MIN_WORKER_NAME_BYTES: usize = 1;
pub const MAX_WORKER_NAME_BYTES: usize = 128;

/// State at the end of a successful lifecycle operation, without an extra poll.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleResult {
    pub render_requested: bool,
    pub loaded: bool,
    /// A named worker still has an active SDK job.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub busy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Present only for an unload status query.
    pub unloaded: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    /// Present for every render, including empty frames.
    pub frame: Option<String>,
}

pub(super) struct Load {
    pub configuration: Value,
    pub initial_render: bool,
}

// Both tags leave the full legacy configuration budget (18 bytes of overhead).
impl From<Load> for Operation {
    fn from(load: Load) -> Self {
        if load.initial_render {
            Self::LoadWithRender(load.configuration)
        } else {
            Self::Load(load.configuration)
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Call(Operation),
    Next(Operation),
    Poll(Operation),
    HostReply(std::result::Result<Value, String>),
}

#[derive(Serialize, Deserialize)]
pub struct SourceParams {
    pub entry: PathBuf,
    pub repository_root: Option<PathBuf>,
    pub location: yinz_types::input::layout::RunPluginLocation,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Operation {
    Eval {
        source: String,
        path: Option<PathBuf>,
        root: Option<Box<SourceParams>>,
    },
    Metadata(crate::ServerMetadata),
    Value(String),
    Invoke(String, Vec<Value>),
    // Match the former pane Invoke's 46 bytes beyond the configuration.
    #[serde(rename = "DescribePaneV1")]
    Describe {
        configuration: Value,
    },
    DescribeNames,
    // Keep the former Invoke envelopes (43, 47 and 44 bytes beyond the arguments).
    #[serde(rename = "BindNamedSteelWorkerToHandler")]
    BindWorker(String),
    WorkerMessage {
        name: String,
        payload: String,
    },
    #[serde(rename = "DeliverEventToNamedSteelWorker")]
    WorkerEvent(Value),
    Load(Value),
    #[serde(rename = "Ldr1")]
    LoadWithRender(Value),
    Tick,
    RetireClient(Actor),
    PermissionResult {
        id: String,
        result: Result<PermissionStatus, String>,
    },
    UnloadStatus,
    Cancel,
    Update(Value),
    Pipe(Value),
    Palette(Value),
    /// One authenticated web request for the SDK's `yinz-web-dispatch`.
    Web(Value),
    Render(usize, usize),
    Unload,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Response {
    // Q, I, P and G are compact JSON lengths of command, client (or
    // null), permission (or null) and generation. Keep 13+Q for bare
    // calls. H costs 44+I+P+Q detached, 69+I+P+Q numeric and
    // 65+I+G+P+Q attached, all within the original scoped admission.
    #[serde(rename = "HostCall")]
    BareHostCall(Value),
    #[serde(rename = "H")]
    HostCall {
        actor: Option<Actor>,
        permission_id: Option<String>,
        command: Value,
    },
    Prefix(Arm),
    Finished(#[serde(deserialize_with = "object")] Finished),
}

// Local admission only. The discarded callback value must fit the original
// standalone reply before the child projects busy and bundles the captures.
#[derive(Serialize)]
pub(super) enum LegacyReply {
    Finished(Arm),
}

// Serde's derived struct visitor also accepts a positional array. Require
// named fields on this JSON wire, including inside the untagged captures.
fn object<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    struct Object<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Object<T> {
        type Value = T;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a Steel response object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<T, A::Error> {
            T::deserialize(serde::de::value::MapAccessDeserializer::new(map))
        }
    }
    d.deserialize_map(Object(std::marker::PhantomData))
}

// Keep ordinary errors byte-compatible. Setup carries at least one message,
// followed by its causes in the order displayed by the host.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub(super) enum FinishedError {
    Message(String),
    Setup { setup: String, causes: Vec<String> },
}

impl FinishedError {
    pub(super) fn setup(error: anyhow::Error) -> Self {
        Self::Setup {
            setup: error.to_string(),
            causes: error.chain().skip(1).map(ToString::to_string).collect(),
        }
    }
}

impl Output {
    pub fn into_lifecycle(self, expect_status: bool) -> anyhow::Result<LifecycleResult> {
        if let Self::Lifecycle(result) = self
            && result.frame.is_none()
            && result.unloaded.is_some() == expect_status
        {
            return Ok(result);
        }
        anyhow::bail!("unexpected Steel lifecycle response")
    }

    pub fn render(result: LifecycleResult) -> anyhow::Result<Self> {
        let LifecycleResult {
            render_requested: false,
            busy: false,
            loaded,
            unloaded: None,
            frame: Some(text),
        } = result
        else {
            anyhow::bail!("invalid Steel render result");
        };
        Ok(if loaded {
            Self::RenderLoaded(text)
        } else {
            Self::RenderBeforeLoad(text)
        })
    }

    pub fn into_render(self) -> anyhow::Result<LifecycleResult> {
        let (loaded, text) = match self {
            Self::Lifecycle(state) if state.frame.is_none() => return Ok(state),
            Self::RenderBeforeLoad(text) => (false, text),
            Self::RenderLoaded(text) => (true, text),
            _ => anyhow::bail!("unexpected Steel render response"),
        };
        Ok(LifecycleResult {
            loaded,
            frame: Some(text),
            ..Default::default()
        })
    }
}

pub(super) const STEEL_CODEC: FrameCodec = FrameCodec::new(MAX_FRAME);
const LIMIT_MESSAGE: &str = "Steel worker frame exceeds 96 MiB";
const SERIALIZE_CONTEXT: &str = "serialize Steel worker frame";

// Preserve the codec's size error with Steel's established diagnostic text.
#[derive(Debug)]
struct SteelFrameLimit(FrameError);

impl fmt::Display for SteelFrameLimit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            FrameError::PayloadTooLarge { .. } => f.write_str(LIMIT_MESSAGE),
            _ => fmt::Display::fmt(&self.0, f),
        }
    }
}

impl std::error::Error for SteelFrameLimit {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Ready,
    Call,
    CallbackRequest,
    CallbackReply,
    Finished,
    Fallback,
    ParentRequest,
    ParentResponse,
}

pub(super) fn frame_error(error: FrameError, phase: Phase) -> anyhow::Error {
    match error {
        FrameError::PayloadTooLarge { .. } => {
            let cause = anyhow::Error::new(SteelFrameLimit(error));
            match phase {
                Phase::Call | Phase::CallbackReply | Phase::ParentResponse => cause,
                _ => cause.context(SERIALIZE_CONTEXT),
            }
        },
        FrameError::UnrepresentableLength => anyhow::Error::new(error),
        FrameError::ReadHeader(cause) => {
            anyhow::Error::new(cause).context("read Steel worker frame length")
        },
        FrameError::ReadReserve(_) => anyhow::Error::new(error).context("read Steel worker frame"),
        FrameError::ReadBody(cause) => anyhow::Error::new(cause).context("read Steel worker frame"),
        FrameError::Decode(cause) => anyhow::Error::new(cause).context("decode Steel worker frame"),
        FrameError::EncodeReserve(_) => anyhow::Error::new(error).context(SERIALIZE_CONTEXT),
        FrameError::Serialize(cause) => anyhow::Error::new(cause).context(SERIALIZE_CONTEXT),
        FrameError::Write(cause) => anyhow::Error::new(cause).context("write Steel worker frame"),
        FrameError::Flush(cause) => anyhow::Error::new(cause).context("flush Steel worker frame"),
    }
}

pub(super) trait FrameIo: Send + Sync + 'static {
    fn wire(&self) -> Option<&std::sync::Mutex<super::server::Wire>> {
        None
    }
    fn check_boundary(&self) -> anyhow::Result<()> {
        Ok(())
    }
    fn input(&self) -> impl Read + '_;
    fn output(&self) -> impl Write + '_;

    fn publish(&self, bytes: &[u8]) -> bool {
        super::diagnostics::publish(
            bytes,
            #[cfg(test)]
            &mut Default::default(),
        )
    }

    #[cfg(test)]
    fn setup(&self, _runtime: &mut crate::Runtime) {}

    #[cfg(test)]
    fn entry_drain(&self, _display: &mut anyhow::Result<String>, _logs: &mut anyhow::Result<Logs>) {
    }

    #[cfg(test)]
    fn callback_limit(&self) -> usize {
        MAX_FRAME
    }

    #[cfg(test)]
    fn entering(&self, _request: &Response) {}

    #[cfg(test)]
    fn provisional(&self, _pending: bool) {}

    fn read_outer(&self) -> anyhow::Result<(Option<Entry>, Request)> {
        #[cfg(test)]
        let codec = self.codec(Phase::Call);
        #[cfg(not(test))]
        let codec = STEEL_CODEC;
        let mut input = self.input();
        let read_error = |error| frame_error(FrameError::ReadHeader(error), Phase::Call);
        let mut length = [0; 4];
        input.read_exact(&mut length).map_err(read_error)?;
        let entry = if length == MAGIC {
            let mut fields = [0; 21];
            input.read_exact(&mut fields).map_err(read_error)?;
            let entry = Entry::decode(fields)?;
            input.read_exact(&mut length).map_err(read_error)?;
            let size = codec
                .decode_header(length)
                .map_err(|e| frame_error(e, Phase::Call))?;
            ensure!(
                size.frame_len()
                    .checked_add(25)
                    .is_some_and(|n| n <= MAX_REQUEST),
                "oversized Steel acting request"
            );
            Some(entry)
        } else {
            None
        };
        let mut frame = length.as_slice().chain(input);
        #[cfg(not(test))]
        let result = codec.read_json(&mut frame);
        #[cfg(test)]
        let result = codec.read_json_with_reserve(&mut frame, |bytes, size| {
            self.reserve(Phase::Call, bytes, size)
        });
        #[cfg(test)]
        self.observe_frame_error(Phase::Call, &result);
        let request = result.map_err(|error| frame_error(error, Phase::Call))?;
        if let Some(entry) = &entry {
            entry.validate(&request)?;
        }
        Ok((entry, request))
    }

    fn read_frame<T: DeserializeOwned>(&self, _phase: Phase) -> std::result::Result<T, FrameError> {
        #[cfg(not(test))]
        let result = STEEL_CODEC.read_json(&mut self.input());
        #[cfg(test)]
        let result = self
            .codec(_phase)
            .read_json_with_reserve(&mut self.input(), |bytes, size| {
                self.reserve(_phase, bytes, size)
            });
        #[cfg(test)]
        self.observe_frame_error(_phase, &result);
        result
    }

    fn write_frame(
        &self,
        _phase: Phase,
        value: &impl Serialize,
    ) -> std::result::Result<(), FrameError> {
        #[cfg(not(test))]
        let result = STEEL_CODEC.write_json(&mut self.output(), value);
        #[cfg(test)]
        let result =
            self.codec(_phase)
                .write_json_with_reserve(&mut self.output(), value, |bytes, size| {
                    self.reserve(_phase, bytes, size)
                });
        #[cfg(test)]
        self.observe_frame_error(_phase, &result);
        result
    }

    fn stage_frame(
        &self,
        _phase: Phase,
        value: &impl Serialize,
    ) -> std::result::Result<Vec<u8>, FrameError> {
        #[cfg(test)]
        self.staging(_phase, value);
        #[cfg(not(test))]
        let result = STEEL_CODEC.encode_json(value);
        #[cfg(test)]
        let result = self
            .codec(_phase)
            .encode_json_with_reserve(value, |bytes, size| self.reserve(_phase, bytes, size));
        #[cfg(test)]
        self.observe_frame_error(_phase, &result);
        result
    }

    #[cfg(test)]
    fn codec(&self, _phase: Phase) -> FrameCodec {
        STEEL_CODEC
    }

    #[cfg(test)]
    fn reserve(
        &self,
        _phase: Phase,
        bytes: &mut Vec<u8>,
        size: usize,
    ) -> std::result::Result<(), std::collections::TryReserveError> {
        bytes.try_reserve_exact(size)
    }

    #[cfg(test)]
    fn observe_frame_error<T>(&self, phase: Phase, result: &std::result::Result<T, FrameError>) {
        if let Err(error) = result {
            self.frame_failed(phase, error);
        }
    }

    #[cfg(test)]
    fn frame_failed(&self, _phase: Phase, _error: &FrameError) {}

    #[cfg(test)]
    fn staging(&self, _phase: Phase, _response: &impl Serialize) {}

    #[cfg(test)]
    fn callback_failed(&self, _error: &anyhow::Error) {}

    #[cfg(test)]
    fn executed(&self, _result: &anyhow::Result<Output>) {}
}

pub(super) use yinz_plugin_protocol::v1::EVAL_LIMIT as FINISHED_LIMIT_MESSAGE;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Finished {
    pub result: Arm,
    pub output: Field,
    pub logs: Logs,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Arm {
    Ok(Output),
    Err(FinishedError),
    // Same costs as Err and CompactErr, but never a module setup error.
    Ent(String),
    CompactEnt(#[serde(deserialize_with = "object")] Marker),
    CompactErr(#[serde(deserialize_with = "object")] Marker),
    EvalLimit,
    Prefixed,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Output {
    Ready,
    Unit,
    Eval(#[serde(with = "values")] EvalOutput),
    Value(Value),
    Lifecycle(#[serde(deserialize_with = "object")] LifecycleResult),
    // Preserve the loaded bit and the old 31-byte render overhead.
    #[serde(rename = "Rld0")]
    RenderBeforeLoad(String),
    #[serde(rename = "Rld1")]
    RenderLoaded(String),
    CompactRld0(#[serde(deserialize_with = "object")] Marker),
    CompactRld1(#[serde(deserialize_with = "object")] Marker),
    CompactValueString(#[serde(deserialize_with = "object")] Marker),
    CompactEval(Vec<Field>),
}

// Eval display belongs to Finished.output alone.
mod values {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        eval: &EvalOutput,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        eval.values.serialize(serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<EvalOutput, D::Error> {
        Ok(EvalOutput {
            values: Vec::deserialize(d)?,
            output: String::new(),
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Marker {
    #[serde(rename = "$yinz-bytes")]
    data: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Field {
    Plain(String),
    Compact(#[serde(deserialize_with = "object")] Marker),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum Logs {
    Plain(String),
    Web(#[serde(deserialize_with = "object")] WebLogs),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WebLogs {
    pub raw: String,
    pub written: usize,
    pub keep: usize,
    pub suffix: Suffix,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Suffix {
    Replace(String),
    Unchanged,
}

impl Finished {
    pub fn empty(result: Arm) -> Self {
        Self {
            result,
            output: Field::Plain(String::new()),
            logs: Logs::Plain(String::new()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ResultKind {
    Unit,
    Eval,
    Value,
    Lifecycle,
    UnloadStatus,
    Render,
}

impl Operation {
    pub fn kind(&self) -> ResultKind {
        match self {
            Self::Metadata(_) => ResultKind::Unit,
            Self::Eval { .. } => ResultKind::Eval,
            Self::Value(_) | Self::Invoke(..) | Self::Describe { .. } | Self::DescribeNames => {
                ResultKind::Value
            },
            Self::UnloadStatus => ResultKind::UnloadStatus,
            Self::Render(..) => ResultKind::Render,
            Self::BindWorker(_)
            | Self::WorkerMessage { .. }
            | Self::WorkerEvent(_)
            | Self::Load(_)
            | Self::LoadWithRender(_)
            | Self::Tick
            | Self::RetireClient(_)
            | Self::PermissionResult { .. }
            | Self::Cancel
            | Self::Update(_)
            | Self::Pipe(_)
            | Self::Palette(_)
            | Self::Web(_)
            | Self::Unload => ResultKind::Lifecycle,
        }
    }
}

impl Marker {
    fn new(text: String) -> anyhow::Result<Self> {
        Ok(serde_json::from_value(compact_bytes::encode(
            text.as_bytes(),
        )?)?)
    }

    fn decode(self, limit: usize) -> anyhow::Result<String> {
        ensure!(
            self.data.len() <= limit.min(compact_bytes::MAX_BYTES).div_ceil(3) * 4,
            "oversized compact Steel field"
        );
        let bytes = compact_bytes::decode(&serde_json::to_value(self)?)?;
        ensure!(bytes.len() <= limit, "oversized Steel field");
        String::from_utf8(bytes).context("invalid Steel field UTF-8")
    }
}

impl Field {
    pub fn decode(self, limit: usize) -> anyhow::Result<String> {
        match self {
            Self::Plain(text) => {
                ensure!(text.len() <= limit, "oversized Steel field");
                Ok(text)
            },
            Self::Compact(marker) => marker.decode(limit),
        }
    }
}

impl Arm {
    pub fn decode(self, eval_limit: usize) -> anyhow::Result<Self> {
        use Output::*;
        Ok(match self {
            Self::Ok(CompactRld0(marker)) => Self::Ok(RenderBeforeLoad(marker.decode(MAX_FRAME)?)),
            Self::Ok(CompactRld1(marker)) => Self::Ok(RenderLoaded(marker.decode(MAX_FRAME)?)),
            Self::Ok(CompactValueString(marker)) => Self::Ok(Value(serde_json::Value::String(
                marker.decode(compact_bytes::MAX_BYTES)?,
            ))),
            Self::CompactEnt(marker) => Self::Ent(marker.decode(MAX_FRAME)?),
            Self::CompactErr(marker) => {
                Self::Err(FinishedError::Message(marker.decode(MAX_FRAME)?))
            },
            Self::Ok(CompactEval(fields)) => {
                let mut remaining = eval_limit;
                let mut values = Vec::new();
                for field in fields {
                    let text = field.decode(remaining)?;
                    remaining -= text.len();
                    values.push(text);
                }
                Self::Ok(Eval(EvalOutput {
                    values,
                    output: String::new(),
                }))
            },
            arm => arm,
        })
    }

    pub fn validate(
        &self,
        kind: ResultKind,
        prefix: bool,
        eval_limit: usize,
    ) -> anyhow::Result<()> {
        use Output::*;
        let valid = match self {
            Self::Ok(Unit) => !prefix && kind == ResultKind::Unit,
            Self::Ok(Lifecycle(result)) => {
                !prefix
                    && result.frame.is_none()
                    && matches!(
                        (kind, result.unloaded),
                        (ResultKind::Lifecycle, None) | (ResultKind::UnloadStatus, Some(_))
                    )
            },
            Self::Ok(RenderBeforeLoad(_) | RenderLoaded(_)) => kind == ResultKind::Render,
            Self::Ok(Value(value)) => {
                kind == ResultKind::Value
                    && value
                        .as_str()
                        .is_none_or(|s| s.len() <= compact_bytes::MAX_BYTES)
            },
            Self::Ok(Eval(eval)) => {
                kind == ResultKind::Eval
                    && eval.values.iter().map(String::len).sum::<usize>() <= eval_limit
            },
            Self::Err(FinishedError::Setup { .. }) => kind == ResultKind::Eval,
            Self::Err(FinishedError::Message(_)) | Self::Ent(_) => true,
            Self::EvalLimit => !prefix && kind == ResultKind::Eval,
            _ => false,
        };
        ensure!(valid, "unexpected Steel operation response");
        Ok(())
    }
}

// The count excludes quotes, so adjacent display fragments share one wrapper.
pub(super) fn escaped(text: &str) -> usize {
    text.as_bytes().iter().fold(0usize, |n, b| {
        n.saturating_add(match b {
            b'"' | b'\\' | 8 | 9 | 10 | 12 | 13 => 2,
            0..=31 => 6,
            _ => 1,
        })
    })
}

/// Apply the pre-bundling Text frame limit once to a complete display drain.
pub fn check_output(text: &str) -> anyhow::Result<()> {
    if text.len() > (MAX_FRAME - 31) / 6 {
        ensure!(escaped(text) <= MAX_FRAME - 31, FINISHED_LIMIT_MESSAGE);
    }
    Ok(())
}

struct Count(usize);
impl Write for Count {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(bytes.len()).min(MAX_FRAME + 1);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn encoded_len(value: &impl Serialize) -> serde_json::Result<usize> {
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value)?;
    Ok(count.0)
}

fn json_len(value: &impl Serialize) -> anyhow::Result<usize> {
    encoded_len(value).context("measure Steel worker result")
}

// Charge the original scoped payload before staging the shorter wire form.
// The bare spelling is unchanged and checked directly by the frame writer.
pub(super) fn scoped_payload_len(
    actor: Option<&Actor>,
    permission_id: &Option<String>,
    command: &Value,
) -> serde_json::Result<usize> {
    let client = actor.map(|a| a.id);
    let overhead = match actor.and_then(|a| a.generation.as_ref()) {
        Some(generation) => 85 + encoded_len(generation)?,
        None => 71,
    };
    // Each count saturates at MAX_FRAME + 1, so this sum also fits usize on 32-bit hosts.
    Ok(overhead + encoded_len(&client)? + encoded_len(permission_id)? + encoded_len(command)?)
}

impl Response {
    pub(super) fn check_callback(&self, codec: &FrameCodec) -> Result<(), FrameError> {
        if let Self::HostCall {
            actor,
            permission_id,
            command,
        } = self
        {
            let len = scoped_payload_len(actor.as_ref(), permission_id, command)
                .map_err(FrameError::Serialize)?;
            codec.checked_size(len)?;
        }
        Ok(())
    }
}

fn marker_len(raw: usize) -> usize {
    r#"{"$yinz-bytes":""}"#.len() + 4 * raw.div_ceil(3)
}

#[derive(Debug, PartialEq)]
pub(super) enum Encoding {
    Plain,
    Compact,
    Prefix,
    Limit,
}

pub(super) struct Layout {
    pub legacy: usize,
    pub encoding: Encoding,
    pub compact_output: bool,
    pub escaped_output: usize,
    pub len: usize,
}

// Measure the old standalone result first. Neither shorter tags nor a compact
// spelling may turn a synchronized size failure into a successful operation.
pub(super) fn layout(
    result: &Arm,
    prior: usize,
    display: &str,
    logs: &Logs,
) -> anyhow::Result<Layout> {
    layout_with(result, prior, display, logs, super::compat::Limits::DEFAULT)
}
pub(super) fn layout_with(
    result: &Arm,
    prior: usize,
    display: &str,
    logs: &Logs,
    limits: super::compat::Limits,
) -> anyhow::Result<Layout> {
    ensure!(
        display.len() <= limits.ports.display,
        "oversized Steel display"
    );
    match logs {
        Logs::Plain(text) => ensure!(text.len() <= limits.ports.log, "oversized Steel logs"),
        Logs::Web(web) => {
            let suffix = match &web.suffix {
                Suffix::Replace(text) => text.len(),
                Suffix::Unchanged => 0,
            };
            ensure!(
                web.written <= limits.ports.log
                    && web.raw.len() <= web.written
                    && web.keep <= limits.ports.log
                    && suffix <= limits.ports.log - web.keep,
                "invalid Steel web diagnostic bounds"
            );
        },
    }
    let output = escaped(display);
    let compact_output = output > limits.compact;
    let output_len = if compact_output {
        marker_len(display.len())
    } else {
        output + 2
    };
    let mut compact = None;
    let (legacy, plain) = match result {
        Arm::Ok(Output::Eval(eval)) => {
            let mut vector = 2 + eval.values.len().saturating_sub(1);
            let mut selected = vector;
            let mut remaining = limits.eval;
            for value in &eval.values {
                ensure!(value.len() <= remaining, "oversized Steel Eval values");
                remaining -= value.len();
                let cost = escaped(value) + 2;
                vector += cost;
                selected += cost.min(marker_len(value.len()));
            }
            let plain = r#"{"Ok":{"Eval":}}"#.len() + vector;
            let smaller = r#"{"Ok":{"CompactEval":}}"#.len() + selected;
            if vector > limits.compact && smaller < plain {
                compact = Some(smaller);
            }
            (
                r#"{"Finished":{"Ok":{"Eval":{"values":,"output":""}}}}"#.len()
                    + vector
                    + prior
                    + output,
                plain,
            )
        },
        Arm::Ok(Output::RenderBeforeLoad(text) | Output::RenderLoaded(text))
        | Arm::Ent(text)
        | Arm::Err(FinishedError::Message(text))
        | Arm::Ok(Output::Value(Value::String(text))) => {
            let (base, tag) = match result {
                Arm::Ok(Output::RenderBeforeLoad(_) | Output::RenderLoaded(_)) => {
                    (r#"{"Ok":{"Rld0":""}}"#, r#"{"Ok":{"CompactRld0":}}"#)
                },
                Arm::Ent(_) | Arm::Err(FinishedError::Message(_)) => {
                    (r#"{"Err":""}"#, r#"{"CompactErr":}"#)
                },
                _ => (
                    r#"{"Ok":{"Value":""}}"#,
                    r#"{"Ok":{"CompactValueString":}}"#,
                ),
            };
            let content = escaped(text);
            let plain = base.len() + content;
            if content > limits.compact && text.len() <= compact_bytes::MAX_BYTES {
                let smaller = tag.len() + marker_len(text.len());
                if smaller < plain {
                    compact = Some(smaller);
                }
            }
            (13 + plain, plain)
        },
        _ => {
            let plain = json_len(result)?;
            (13 + plain, plain)
        },
    };
    let len = r#"{"Finished":{"result":,"output":,"logs":}}"#.len()
        + compact.unwrap_or(plain)
        + output_len
        + json_len(logs)?;
    let encoding = select_encoding(legacy, len, compact.is_some(), limits.ports.frame);
    Ok(Layout {
        legacy,
        encoding,
        compact_output,
        len,
        escaped_output: output,
    })
}

#[cfg(test)]
fn encoding(legacy: usize, len: usize, compact: bool) -> Encoding {
    select_encoding(legacy, len, compact, MAX_FRAME)
}
fn select_encoding(legacy: usize, len: usize, compact: bool, max: usize) -> Encoding {
    if legacy > max {
        Encoding::Limit
    } else if len > max {
        Encoding::Prefix
    } else if compact {
        Encoding::Compact
    } else {
        Encoding::Plain
    }
}

impl Arm {
    pub fn compact(self) -> anyhow::Result<Self> {
        Ok(match self {
            Self::Ent(text) => Self::CompactEnt(Marker::new(text)?),
            Self::Err(FinishedError::Message(text)) => Self::CompactErr(Marker::new(text)?),
            Self::Ok(Output::RenderBeforeLoad(text)) => {
                Self::Ok(Output::CompactRld0(Marker::new(text)?))
            },
            Self::Ok(Output::RenderLoaded(text)) => {
                Self::Ok(Output::CompactRld1(Marker::new(text)?))
            },
            Self::Ok(Output::Value(Value::String(text))) => {
                Self::Ok(Output::CompactValueString(Marker::new(text)?))
            },
            Self::Ok(Output::Eval(eval)) => {
                let fields = eval
                    .values
                    .into_iter()
                    .map(|v| {
                        if marker_len(v.len()) < escaped(&v) + 2 {
                            Ok(Field::Compact(Marker::new(v)?))
                        } else {
                            Ok(Field::Plain(v))
                        }
                    })
                    .collect::<anyhow::Result<_>>()?;
                Self::Ok(Output::CompactEval(fields))
            },
            _ => anyhow::bail!("invalid Steel compact result"),
        })
    }
}

pub(super) fn display_field(output: String, compact: bool) -> anyhow::Result<Field> {
    if compact {
        Ok(Field::Compact(Marker::new(output)?))
    } else {
        Ok(Field::Plain(output))
    }
}

#[cfg(test)]
#[path = "../unit/worker_protocol.rs"]
pub(super) mod tests;
