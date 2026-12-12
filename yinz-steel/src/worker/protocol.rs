use std::{
    fmt,
    io::{Read, Write},
    path::PathBuf,
};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use yinz_plugin_protocol::frame::{FrameCodec, FrameError};

use super::MAX_FRAME;
use crate::EvalOutput;

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Call(Operation),
    HostReply(std::result::Result<Value, String>),
    SourceReply(std::result::Result<crate::modules::ModuleSource, String>),
    ResolverReply(std::result::Result<String, String>),
}

#[derive(Serialize, Deserialize)]
pub(super) enum Operation {
    Eval {
        source: String,
        path: Option<PathBuf>,
        origin: Option<String>,
    },
    Metadata(crate::ServerMetadata),
    Value(String),
    Invoke(String, Vec<Value>),
    Load(Value),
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
    SourceRequest { origin: String, specifier: String },
    ResolverRequest(Option<String>),
    Finished(std::result::Result<Output, String>),
}

#[derive(Serialize, Deserialize)]
pub(super) enum Output {
    Ready,
    Unit,
    Eval(EvalOutput),
    Value(Value),
    Changed(bool),
    Text(String),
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
