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

/// ClientId's normal serialization omits the attachment generation.
#[derive(Debug, Serialize, Deserialize)]
pub struct Actor {
    pub id: u32,
    /// Canonical attachment UUID when the client has an attachment.
    pub generation: Option<String>,
}

impl Actor {
    pub fn into_sdk(self) -> Value {
        match self.generation {
            Some(generation) => serde_json::json!({"id": self.id, "generation": generation}),
            None => Value::from(self.id),
        }
    }
}

/// State at the end of a successful lifecycle operation, without an extra poll.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LifecycleResult {
    pub render_requested: bool,
    pub loaded: bool,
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
    Output,
    Logs,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Response {
    HostCall(Value),
    Finished(std::result::Result<Output, FinishedError>),
}

// Keep ordinary errors byte-compatible. Setup carries at least one message,
// followed by its causes in the order displayed by the host.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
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

#[derive(Serialize, Deserialize)]
pub(super) enum Output {
    Ready,
    Unit,
    Eval(EvalOutput),
    Value(Value),
    Lifecycle(LifecycleResult),
    // Render never requests another draw or carries unload status. Encode the
    // remaining bit in the tag to keep the 31-byte Finished/Ok/Text overhead.
    #[serde(rename = "Rld0")]
    RenderBeforeLoad(String),
    #[serde(rename = "Rld1")]
    RenderLoaded(String),
    Text(String),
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
    fn entering(&self, _request: &Response) {}

    #[cfg(test)]
    fn provisional(&self, _pending: bool) {}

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
        value: &Response,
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
    fn staging(&self, _phase: Phase, _response: &Response) {}

    #[cfg(test)]
    fn callback_failed(&self, _error: &anyhow::Error) {}

    #[cfg(test)]
    fn executed(&self, _result: &anyhow::Result<Output>) {}
}

#[cfg(test)]
#[path = "../unit/worker_protocol.rs"]
pub(super) mod tests;
