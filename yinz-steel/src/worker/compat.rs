//! The Steel projection of v1. Keep the old serializer for standalone admission.
use super::protocol::*;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use yinz_plugin_protocol::v1 as v;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    pub source: String,
    pub path: Option<PathBuf>,
    pub root: SourceParams,
}

pub(super) fn admit(request: &Request) -> Result<()> {
    STEEL_CODEC
        .checked_size(v::measure(request)?)
        .map_err(|e| frame_error(e, Phase::ParentRequest))?;
    Ok(())
}

impl Operation {
    fn public(self) -> Result<v::Operation> {
        use v::Operation as O;
        use Operation::*;
        Ok(match self {
            Load(configuration) => O::Load(v::Load {
                configuration,
                initial_render: false,
            }),
            LoadWithRender(configuration) => O::Load(v::Load {
                configuration,
                initial_render: true,
            }),
            Update(event) => O::Update(v::Event { event }),
            WorkerEvent(event) => O::Event(v::Event { event }),
            WorkerMessage { name, payload } => O::Message(v::Message { name, payload }),
            Tick => O::Tick,
            Unload => O::Unload,
            UnloadStatus => O::UnloadStatus,
            Cancel => O::Cancel,
            RetireClient(client) => O::RetireClient(v::Retire { client }),
            PermissionResult { id, result } => O::PermissionResult(v::Permission {
                id,
                outcome: result,
            }),
            Render(rows, columns) => O::Render(v::Render { rows, columns }),
            Pipe(message) => O::Pipe(v::Delivery { message }),
            Palette(message) => O::Palette(v::Delivery { message }),
            Web(request) => O::Web(v::Web { request }),
            Describe { configuration } => O::Describe(v::Configuration { configuration }),
            DescribeNames => O::DescribeNames,
            Eval {
                source,
                path: None,
                root: None,
            } => O::Eval(v::Eval { source }),
            _ => bail!("operation unavailable in protocol 1"),
        })
    }
}
impl From<v::Operation> for Operation {
    fn from(op: v::Operation) -> Self {
        use v::Operation::*;
        match op {
            Load(l) if l.initial_render => Self::LoadWithRender(l.configuration),
            Load(l) => Self::Load(l.configuration),
            Update(e) => Self::Update(e.event),
            Event(e) => Self::WorkerEvent(e.event),
            Message(m) => Self::WorkerMessage {
                name: m.name,
                payload: m.payload,
            },
            Tick => Self::Tick,
            Unload => Self::Unload,
            UnloadStatus => Self::UnloadStatus,
            Cancel => Self::Cancel,
            RetireClient(r) => Self::RetireClient(r.client),
            PermissionResult(r) => Self::PermissionResult {
                id: r.id,
                result: r.outcome,
            },
            Render(r) => Self::Render(r.rows, r.columns),
            Pipe(m) => Self::Pipe(m.message),
            Palette(m) => Self::Palette(m.message),
            Web(r) => Self::Web(r.request),
            Describe(d) => Self::Describe {
                configuration: d.configuration,
            },
            DescribeNames => Self::DescribeNames,
            Eval(e) => Self::Eval {
                source: e.source,
                path: None,
                root: None,
            },
        }
    }
}
pub(super) fn call(
    request: Request,
    entry: Option<Entry>,
    exchange_id: u64,
    generation: u64,
) -> Result<v::Call> {
    admit(&request)?;
    let (group, op) = match request {
        Request::Call(o) => (v::Group::Start, o),
        Request::Next(o) => (v::Group::Continue, o),
        Request::Poll(o) => (v::Group::ResetDisplay, o),
        _ => bail!("expected outer request"),
    };
    let (entry, actor) = match entry {
        None => (v::Entry::Enter, None),
        Some(Entry::Enter(a)) => (v::Entry::Enter, Some(a)),
        Some(Entry::Restore(a)) => (v::Entry::Restore, Some(a)),
    };
    Ok(v::Call {
        exchange_id,
        generation,
        actor,
        entry,
        group,
        operation: op.public()?,
    })
}
pub(super) fn request(call: v::Call) -> Result<(Option<Entry>, Request)> {
    let entry = call.actor.map(|a| match call.entry {
        v::Entry::Enter => Entry::Enter(a),
        v::Entry::Restore => Entry::Restore(a),
    });
    let op = call.operation.into();
    let request = match call.group {
        v::Group::Start => Request::Call(op),
        v::Group::Continue => Request::Next(op),
        v::Group::ResetDisplay => Request::Poll(op),
    };
    if let Some(e) = &entry {
        e.validate(&request)?
    }
    admit(&request)?;
    Ok((entry, request))
}

pub(super) fn terminal(
    id: u64,
    worker: bool,
    names: bool,
    arm: Arm,
    display: String,
    logs: Logs,
) -> Result<v::Finished> {
    let mut f = v::Finished::success(id, v::Value::Unit);
    f.busy = worker.then_some(false);
    f.output = display.into();
    f.diagnostics = match logs {
        Logs::Plain(s) => s,
        Logs::Web(w) => {
            f.edit = Some(v::Edit {
                written: w.written,
                keep: w.keep,
                suffix: match w.suffix {
                    Suffix::Unchanged => v::Suffix::Unchanged,
                    Suffix::Replace(s) => v::Suffix::Replace(s),
                },
            });
            w.raw
        },
    }
    .into();
    f.value = match arm {
        Arm::Err(FinishedError::Message(m)) => Err(m),
        Arm::Err(FinishedError::Setup { setup, causes }) => {
            f.error_detail = Some(v::ErrorDetail::Setup(causes));
            Err(setup)
        },
        Arm::Ent(m) => {
            f.error_detail = Some(v::ErrorDetail::Entry);
            Err(m)
        },
        Arm::EvalLimit => {
            f.error_detail = Some(v::ErrorDetail::EvalLimit);
            Err(FINISHED_LIMIT_MESSAGE.into())
        },
        Arm::Ok(Output::Lifecycle(l)) => {
            f.render_requested = l.render_requested;
            f.loaded = l.loaded;
            f.busy = worker.then_some(l.busy);
            Ok(l.unloaded.map_or(v::Value::Unit, |finished| {
                v::Value::Status(v::Status { finished })
            }))
        },
        Arm::Ok(Output::RenderBeforeLoad(s)) => Ok(v::Value::Frame(s)),
        Arm::Ok(Output::RenderLoaded(s)) => {
            f.loaded = true;
            Ok(v::Value::Frame(s))
        },
        Arm::Ok(Output::Value(value)) if names => Ok(v::Value::Names(value)),
        Arm::Ok(Output::Value(value)) => Ok(v::Value::Pane(value)),
        Arm::Ok(Output::Eval(eval)) => Ok(v::Value::Eval(v::Values {
            values: eval.values,
        })),
        Arm::Ok(Output::Unit) => Ok(v::Value::Unit),
        _ => bail!("unexpected Steel result"),
    };
    Ok(f)
}

pub(super) fn diagnostics(port: v::Port, edit: Option<v::Edit>) -> Result<Logs> {
    let raw = port.into_text(crate::MAX_OUTPUT_BYTES)?;
    Ok(match edit {
        None => Logs::Plain(raw),
        Some(edit) => Logs::Web(WebLogs {
            raw,
            written: edit.written,
            keep: edit.keep,
            suffix: match edit.suffix {
                v::Suffix::Unchanged => Suffix::Unchanged,
                v::Suffix::Replace(s) => Suffix::Replace(s),
            },
        }),
    })
}

pub(super) fn finished(f: v::Finished, kind: ResultKind) -> Result<Finished> {
    let output = Field::Plain(f.output.into_text(crate::MAX_RENDER_BYTES)?);
    let logs = diagnostics(f.diagnostics, f.edit)?;
    let state = LifecycleResult {
        render_requested: f.render_requested,
        loaded: f.loaded,
        busy: f.busy.unwrap_or_default(),
        ..Default::default()
    };
    let result = match f.value {
        Err(message) => match f.error_detail {
            Some(v::ErrorDetail::Entry) => Arm::Ent(message),
            Some(v::ErrorDetail::Setup(causes)) => Arm::Err(FinishedError::Setup {
                setup: message,
                causes,
            }),
            Some(v::ErrorDetail::InitErrorLimit(v::Origin::Setup)) => {
                Arm::Err(FinishedError::Setup {
                    setup: message,
                    causes: vec![],
                })
            },
            Some(v::ErrorDetail::EvalLimit) => {
                ensure!(message == FINISHED_LIMIT_MESSAGE, "unexpected Eval limit");
                Arm::EvalLimit
            },
            _ => Arm::Err(FinishedError::Message(message)),
        },
        Ok(value) => Arm::Ok(match value {
            v::Value::Unit if kind == ResultKind::Eval => Output::Eval(crate::EvalOutput {
                values: vec![],
                output: String::new(),
            }),
            v::Value::Unit => Output::Lifecycle(state),
            v::Value::Status(s) => Output::Lifecycle(LifecycleResult {
                unloaded: Some(s.finished),
                ..state
            }),
            v::Value::Frame(text) => Output::render(LifecycleResult {
                frame: Some(text),
                ..state
            })?,
            v::Value::Unchanged => Output::Lifecycle(state),
            v::Value::Pane(value) | v::Value::Names(value) => Output::Value(value),
            v::Value::Eval(e) => Output::Eval(crate::EvalOutput {
                values: e.values,
                output: String::new(),
            }),
        }),
    };
    Ok(Finished {
        result,
        output,
        logs,
    })
}
pub(super) fn root(params: &SourceParams) -> Result<PathBuf> {
    Ok(match &params.repository_root {
        Some(root) => root.clone(),
        None => params
            .entry
            .parent()
            .context("missing entry directory")?
            .to_owned(),
    })
}

pub(super) fn control(id: u64, next: u64) -> [u8; 20] {
    let mut bytes = [0; 20];
    bytes[..4].copy_from_slice(b"YZC1");
    bytes[4..12].copy_from_slice(&id.to_be_bytes());
    bytes[12..].copy_from_slice(&next.to_be_bytes());
    bytes
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum Native {
    Evaluated {
        output: Field,
        diagnostics: String,
    },
    ContinueInit(()),
    SInit {
        id: u32,
        generation: u64,
        role: v::Role,
        location_ref: u64,
    },
    SMeta(v::ServerMetadata),
    SRoot(Source),
    SFinish1(Finished),
    Prefix(Arm),
    HostCall(serde_json::Value),
    H {
        actor: Option<Actor>,
        permission_id: Option<String>,
        command: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        g: Option<usize>,
    },
}

#[derive(Clone, Copy)]
pub(super) struct Limits {
    pub ports: v::PortLimits,
    pub eval: usize,
    pub compact: usize,
}
impl Limits {
    pub const DEFAULT: Self = Self {
        ports: v::PORTS,
        eval: crate::MAX_EVAL_BYTES,
        compact: 32 << 20,
    };
    #[cfg(any(test, feature = "test-support"))]
    pub const REDUCED: Self = Self {
        ports: v::PortLimits {
            frame: 8192,
            display: 2048,
            log: 256,
        },
        eval: 2048,
        compact: 2048,
    };
    #[cfg(any(test, feature = "test-support"))]
    pub fn reduced_args() -> [String; 6] {
        let Self {
            ports,
            compact,
            eval,
        } = Self::REDUCED;
        [
            "reduced-1".into(),
            ports.frame.to_string(),
            compact.to_string(),
            ports.display.to_string(),
            ports.log.to_string(),
            eval.to_string(),
        ]
    }
    pub fn codec(self) -> v::FrameCodec {
        v::FrameCodec::new(self.ports.frame)
    }
    pub fn admit(self, request: &Request) -> Result<()> {
        self.codec()
            .checked_size(v::measure(request)?)
            .map_err(|e| frame_error(e, Phase::ParentRequest))?;
        Ok(())
    }
}
