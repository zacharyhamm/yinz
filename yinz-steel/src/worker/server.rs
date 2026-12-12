use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::{
    io::{self, Read, Write},
    sync::{Arc, Mutex},
};
use yinz_plugin_protocol::frame::FrameError;

use super::diagnostics::Record;
use super::protocol::{
    self, frame_error, Arm, Encoding, Finished, FinishedError, FrameIo, LegacyReply, Load, Logs,
    Operation, Output, Phase, Request, Response, SourceParams, Suffix, WebLogs,
    FINISHED_LIMIT_MESSAGE,
};
use super::{Entry, LifecycleResult};
use crate::{modules::SourceRoot, Runtime};

mod wire;
pub(super) use wire::Wire;
struct Stdio(Option<Mutex<Wire>>);

impl FrameIo for Stdio {
    fn wire(&self) -> Option<&Mutex<Wire>> {
        self.0.as_ref()
    }
    fn check_boundary(&self) -> Result<()> {
        wire::boundary()
    }
    fn input(&self) -> impl Read + '_ {
        wire::input()
    }

    fn output(&self) -> impl Write + '_ {
        io::stdout().lock()
    }
}

pub fn run_worker() -> Result<()> {
    confine_process().context("limit Steel worker resources")?;
    run(Stdio(Some(Mutex::new(Wire::start(
        super::compat::Limits::DEFAULT,
    )?))))
}

#[cfg(feature = "test-support")]
pub fn run_history() -> Result<()> {
    confine_process().context("limit Steel worker resources")?;
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args == [super::ARG] {
        return run(Stdio(None));
    }
    anyhow::ensure!(
        args == super::compat::Limits::reduced_args(),
        "unknown Steel test profile"
    );
    run(Stdio(Some(Mutex::new(Wire::start(
        super::compat::Limits::REDUCED,
    )?))))
}

struct CallbackFailure {
    phase: Phase,
    error: FrameError,
    message: &'static str,
}

struct Transport<T> {
    io: T,
    // The guest bridges turn callback errors into text. Keep the first reservation
    // error for the loop, even if the guest catches its provisional diagnostic.
    failure: Mutex<Option<CallbackFailure>>,
}

struct EntryCapture {
    display: String,
    logs: Logs,
    failure: Option<(String, Phase)>,
}

impl<T: FrameIo> Transport<T> {
    // Checkpoint the old Invoke locally. Do not execute the body until
    // the guest, both independent drains and the discarded return all pass.
    fn enter(
        &self,
        runtime: &mut Runtime,
        setter: &steel::RootedSteelVal,
        entry: Entry,
    ) -> Result<EntryCapture> {
        let fresh = matches!(entry, Entry::Enter(_));
        let (Entry::Enter(actor) | Entry::Restore(actor)) = entry;
        let actor = actor.into_sdk();
        let selected = runtime.select_actor(setter, &actor);
        if !fresh && selected.is_ok() {
            return Ok(EntryCapture {
                display: String::new(),
                logs: Logs::Plain(String::new()),
                failure: None,
            });
        }
        let result = selected.and_then(|()| {
            runtime
                .invoke("yinz-async-enter", vec![actor.clone()])
                .map(Output::Value)
        });
        self.check_failure()?;
        let mut result = result.map_err(operation_error);
        let (display, logs) = drain(runtime, &mut result);
        #[cfg(test)]
        let (display, logs) = {
            let (mut display, mut logs) = (display, logs);
            self.io.entry_drain(&mut display, &mut logs);
            (display, logs)
        };
        let (arm, display, logs) = finish_capture(result, display, logs);
        let failure = match arm {
            Arm::Err(FinishedError::Message(error)) => Some((error, Phase::Finished)),
            Arm::Ok(value) => {
                if admit_worker_value(&self.io, value)? {
                    // A wrapper can change the actor before returning.
                    runtime
                        .select_actor(setter, &actor)
                        .err()
                        .map(|error| (format!("{error:#}"), Phase::Finished))
                } else {
                    Some((FINISHED_LIMIT_MESSAGE.into(), Phase::Fallback))
                }
            },
            _ => unreachable!("entry produces a value or a message"),
        };
        Ok(EntryCapture {
            display,
            logs,
            failure,
        })
    }

    fn exchange(&self, request: Response) -> Result<Request> {
        #[cfg(test)]
        self.io.entering(&request);
        let pending = self
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|failure| failure.message);
        if let Some(message) = pending {
            #[cfg(test)]
            self.io.provisional(true);
            return Err(anyhow!(message));
        }
        #[cfg(not(test))]
        let codec = protocol::STEEL_CODEC;
        #[cfg(test)]
        let codec = yinz_plugin_protocol::frame::FrameCodec::new(
            self.io.callback_limit().min(super::MAX_FRAME),
        );
        request
            .check_callback(&codec)
            .map_err(|error| self.callback_error(error, Phase::CallbackRequest))?;
        if let Some(wire) = self.io.wire() {
            return wire
                .lock()
                .map_err(|_| anyhow!("runner state poisoned"))?
                .callback(request, self);
        }
        self.io
            .write_frame(Phase::CallbackRequest, &request)
            .map_err(|error| self.callback_error(error, Phase::CallbackRequest))?;
        self.io
            .read_frame(Phase::CallbackReply)
            .map_err(|error| self.callback_error(error, Phase::CallbackReply))
    }

    fn check_failure(&self) -> Result<()> {
        let failure = self
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(failure) = failure {
            return Err(frame_error(failure.error, failure.phase));
        }
        if let Some(wire) = self.io.wire() {
            wire.lock()
                .map_err(|_| anyhow!("runner state poisoned"))?
                .check()?;
        }
        Ok(())
    }

    fn callback_error(&self, error: FrameError, phase: Phase) -> anyhow::Error {
        let message = match error {
            FrameError::ReadReserve(_) => "reserve Steel worker frame payload buffer",
            FrameError::EncodeReserve(_) => "reserve Steel worker frame encoding buffer",
            error => {
                let error = frame_error(error, phase);
                #[cfg(test)]
                self.io.callback_failed(&error);
                return error;
            },
        };
        let mut first = self
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(saved) = first.as_ref() {
            return anyhow!(saved.message);
        }
        *first = Some(CallbackFailure {
            phase,
            error,
            message,
        });
        let record = match (phase, first.as_ref().map(|f| &f.error)) {
            (Phase::CallbackRequest, Some(FrameError::EncodeReserve(cause))) => {
                Some(Record::new(cause))
            },
            _ => None,
        };
        drop(first);
        // A handler can run forever once this error becomes catchable.
        if let Some(record) = record {
            self.io.publish(record.bytes());
        }
        #[cfg(test)]
        self.io.provisional(false);
        anyhow!(message)
    }
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
pub(super) fn run_fixture(io: impl FrameIo) -> Result<()> {
    run(io)
}

fn run(io: impl FrameIo) -> Result<()> {
    let transport = Arc::new(Transport {
        io,
        failure: Mutex::new(None),
    });
    let mut runtime = Runtime::with_worker_host({
        let transport = Arc::clone(&transport);
        move |scope, command| {
            let request = match scope {
                crate::bridge::Scope::Bare => Response::BareHostCall(command),
                crate::bridge::Scope::Scoped {
                    actor,
                    permission_id,
                } => Response::HostCall {
                    actor,
                    permission_id,
                    command,
                },
            };
            match transport.exchange(request)? {
                Request::HostReply(reply) => reply.map_err(|error| anyhow!(error)),
                _ => Err(anyhow!("expected Steel host reply")),
            }
        }
    })?;
    let pending = runtime.worker_pending_reader()?;
    let setter = runtime.actor_setter()?;
    let mut bound = false;
    let mut sources = None;
    #[cfg(test)]
    transport.io.setup(&mut runtime);
    if let Some(wire) = transport.io.wire() {
        let wire = wire.lock().map_err(|_| anyhow!("runner state poisoned"))?;
        runtime.eval_limit = wire.limits.eval;
        wire.ready(&transport.io)?;
    } else {
        transport
            .io
            .write_frame(
                Phase::Ready,
                &Response::Finished(Finished::empty(Arm::Ok(Output::Ready))),
            )
            .map_err(|error| frame_error(error, Phase::Ready))?;
    }
    let mut completed = false;
    let mut prior = 0;
    let mut raw = 0;
    loop {
        let (entry, request) = if let Some(wire) = transport.io.wire() {
            wire.lock()
                .map_err(|_| anyhow!("runner state poisoned"))?
                .read(&mut runtime, &transport.io)?
        } else {
            transport.io.read_outer()?
        };
        let mut operation = match request {
            Request::Call(op) => {
                runtime.output.reset_charge()?;
                runtime.logs.reset_charge()?;
                raw = 0;
                *runtime
                    .web_diagnostics
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Default::default();
                prior = 0;
                op
            },
            Request::Next(op) if completed => op,
            Request::Poll(Operation::Tick) if completed => {
                runtime.output.reset_charge()?;
                prior = 0;
                Operation::Tick
            },
            _ => anyhow::bail!("unexpected Steel host reply"),
        };
        let mut display = String::new();
        let mut diagnostics = Logs::Plain(String::new());
        if let Some(entry) = entry {
            let capture = transport.enter(&mut runtime, &setter, entry)?;
            if let Some((message, phase)) = capture.failure {
                raw += capture.logs.written();
                prior = respond(
                    &transport.io,
                    Arm::Ent(message),
                    prior,
                    capture.display,
                    capture.logs,
                    phase,
                )?;
                completed = true;
                continue;
            }
            display = capture.display;
            diagnostics = capture.logs;
        }
        if matches!(operation, Operation::Render(..)) {
            display.clear();
            prior = 0;
        }
        let binding = matches!(operation, Operation::BindWorker(_));
        let worker_call = binding
            || matches!(
                operation,
                Operation::WorkerMessage { .. } | Operation::WorkerEvent(_)
            );
        let settlement = bound
            && matches!(
                operation,
                Operation::Tick | Operation::PermissionResult { .. }
            );
        let setup = match &mut operation {
            Operation::Eval { root, .. } => root.take(),
            _ => None,
        };
        let result = setup
            .map_or(Ok(()), |params| {
                install_root(&mut runtime, &mut sources, *params)
            })
            .map(|()| {
                let result = execute(&mut runtime, operation, sources.as_mut());
                #[cfg(test)]
                transport.io.executed(&result);
                result
            });
        transport.check_failure()?;
        // A saved reservation fault takes precedence over formatting any guest error.
        let result = match result {
            Ok(executed) => executed.map_err(operation_error),
            Err(setup) => Err(FinishedError::setup(setup)),
        };
        let mut phase = Phase::Finished;
        let mut project = |mut state: LifecycleResult| {
            state.busy = runtime.worker_busy(&pending).map_err(operation_error)?;
            bound |= binding;
            Ok(Output::Lifecycle(state))
        };
        let result = match result {
            Ok(value @ Output::Value(_)) if worker_call => {
                // Drop both the ignored return and its scratch frame before
                // sampling the SDK slot. Only the bundled outcome goes on the wire.
                if admit_worker_value(&transport.io, value)? {
                    project(LifecycleResult::default())
                } else {
                    phase = Phase::Fallback;
                    Err(FinishedError::Message(FINISHED_LIMIT_MESSAGE.into()))
                }
            },
            Ok(Output::Lifecycle(state)) if settlement => project(state),
            other => other,
        };
        let (result, output, logs) = capture(&runtime, result);
        if display.is_empty() {
            display = output;
        } else {
            display.push_str(&output);
        }
        let logs = diagnostics.followed_by(logs, raw);
        raw += logs.written();
        prior = respond(&transport.io, result, prior, display, logs, phase)?;
        completed = true;
    }
}

impl Logs {
    fn written(&self) -> usize {
        match self {
            Self::Plain(text) => text.len(),
            Self::Web(web) => web.written,
        }
    }

    // The suffix is a snapshot, not another log record. Its keep offset
    // includes previous Next calls as well as both halves of this request.
    fn followed_by(self, body: Self, prior: usize) -> Self {
        if matches!(&self, Self::Plain(text) if text.is_empty()) {
            return body;
        }
        if matches!(&body, Self::Plain(text) if text.is_empty()) {
            return self;
        }
        let written = self.written() + body.written();
        let (mut raw, previous) = match self {
            Self::Plain(text) => (text, None),
            Self::Web(web) => (web.raw, Some(web.suffix)),
        };
        let (keep, suffix) = match body {
            Self::Plain(text) => {
                raw.push_str(&text);
                let Some(suffix) = previous else {
                    return Self::Plain(raw);
                };
                (prior + written, suffix)
            },
            Self::Web(web) => {
                raw.push_str(&web.raw);
                let suffix = match web.suffix {
                    Suffix::Unchanged => previous.unwrap_or(Suffix::Unchanged),
                    replace => replace,
                };
                (web.keep, suffix)
            },
        };
        raw.truncate(raw.floor_char_boundary(keep.saturating_sub(prior).min(raw.len())));
        Self::Web(WebLogs {
            raw,
            written,
            keep,
            suffix,
        })
    }
}

fn operation_error(error: anyhow::Error) -> FinishedError {
    FinishedError::Message(format!("{error:#}"))
}

fn admit_worker_value(io: &impl FrameIo, value: Output) -> Result<bool> {
    let projection = LegacyReply::Finished(Arm::Ok(value));
    if let Some(wire) = io.wire() {
        let limits = wire
            .lock()
            .map_err(|_| anyhow!("runner state poisoned"))?
            .limits;
        return Ok(yinz_plugin_protocol::v1::measure(&projection)? <= limits.ports.frame);
    }
    match io.stage_frame(Phase::Finished, &projection) {
        Ok(_) => Ok(true),
        Err(FrameError::PayloadTooLarge { .. }) => Ok(false),
        Err(error) => Err(frame_error(error, Phase::Finished)),
    }
}

fn capture(runtime: &Runtime, mut result: Result<Output, FinishedError>) -> (Arm, String, Logs) {
    let (display, logs) = drain(runtime, &mut result);
    finish_capture(result, display, logs)
}

fn drain(
    runtime: &Runtime,
    result: &mut Result<Output, FinishedError>,
) -> (Result<String>, Result<Logs>) {
    let display = match result {
        Ok(Output::Eval(eval)) => Ok(std::mem::take(&mut eval.output)),
        _ => runtime.output.take(true),
    };
    let logs = (|| -> Result<Logs> {
        let mut raw = runtime.logs.take(true)?;
        let total = runtime
            .logs
            .0
            .lock()
            .map_err(|_| anyhow!("Steel output lock poisoned"))?
            .prior;
        let (keep, suffix) = runtime
            .web_diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fragment(
                total,
                |error| runtime.diagnostic(error),
                crate::MAX_OUTPUT_BYTES,
            );
        Ok(match suffix {
            None if keep == total => Logs::Plain(raw),
            suffix => {
                let written = raw.len();
                let visible = keep.saturating_sub(total - written);
                raw.truncate(raw.floor_char_boundary(visible));
                Logs::Web(WebLogs {
                    raw,
                    written,
                    keep,
                    suffix: suffix.map_or(Suffix::Unchanged, Suffix::Replace),
                })
            },
        })
    })();
    (display, logs)
}

fn finish_capture(
    mut result: Result<Output, FinishedError>,
    display: Result<String>,
    logs: Result<Logs>,
) -> (Arm, String, Logs) {
    let output = display.unwrap_or_else(|error| {
        if result.is_ok() {
            result = Err(FinishedError::Message(format!(
                "reading Steel plugin output: {error:#}"
            )));
        }
        String::new()
    });
    let logs = logs.unwrap_or_else(|error| {
        if result.is_ok() {
            result = Err(FinishedError::Message(format!(
                "reading Steel plugin diagnostics: {error:#}"
            )));
        }
        Logs::Plain(String::new())
    });
    (
        match result {
            Ok(value) => Arm::Ok(value),
            Err(error) => Arm::Err(error),
        },
        output,
        logs,
    )
}

pub(super) fn respond(
    io: &impl FrameIo,
    result: Arm,
    prior: usize,
    output: String,
    logs: Logs,
    phase: Phase,
) -> Result<usize> {
    let layout = if let Some(wire) = io.wire() {
        let limits = wire
            .lock()
            .map_err(|_| anyhow!("runner state poisoned"))?
            .limits;
        protocol::layout_with(&result, prior, &output, &logs, limits)?
    } else {
        protocol::layout(&result, prior, &output, &logs)?
    };
    let next = if matches!(result, Arm::Ok(Output::Eval(_))) {
        0
    } else {
        prior + layout.escaped_output
    };
    send_result(io, result, output, logs, layout, phase)?;
    Ok(next)
}

fn send_result(
    io: &impl FrameIo,
    mut result: Arm,
    output: String,
    logs: Logs,
    layout: protocol::Layout,
    mut phase: Phase,
) -> Result<()> {
    if let Some(wire) = io.wire() {
        if matches!(layout.encoding, Encoding::Limit) {
            result = match result {
                Arm::Ok(Output::Eval(_)) => Arm::EvalLimit,
                Arm::Ent(_) => Arm::Ent(FINISHED_LIMIT_MESSAGE.into()),
                _ => Arm::Err(FinishedError::Message(FINISHED_LIMIT_MESSAGE.into())),
            };
        }
        return wire
            .lock()
            .map_err(|_| anyhow!("runner state poisoned"))?
            .finish(io, result, output, logs);
    }
    let mut prefix = None;
    match layout.encoding {
        Encoding::Limit => {
            let eval = matches!(result, Arm::Ok(Output::Eval(_)));
            let entry = matches!(result, Arm::Ent(_));
            if matches!(
                result,
                Arm::Ok(Output::RenderBeforeLoad(_) | Output::RenderLoaded(_))
            ) {
                // Keep the capped serializer and its fatal allocation faults on this path.
                match io.stage_frame(
                    Phase::Finished,
                    &Response::Finished(Finished::empty(result)),
                ) {
                    Err(FrameError::PayloadTooLarge { .. }) => (),
                    Err(error) => return Err(frame_error(error, Phase::Finished)),
                    Ok(_) => anyhow::bail!("unexpected Steel frame size"),
                }
            }
            result = if eval {
                Arm::EvalLimit
            } else if entry {
                Arm::Ent(FINISHED_LIMIT_MESSAGE.into())
            } else {
                Arm::Err(FinishedError::Message(FINISHED_LIMIT_MESSAGE.into()))
            };
            phase = Phase::Fallback;
        },
        Encoding::Prefix => {
            prefix = Some(
                io.stage_frame(phase, &Response::Prefix(result))
                    .map_err(|error| frame_error(error, phase))?,
            );
            result = Arm::Prefixed;
        },
        Encoding::Compact => result = result.compact()?,
        Encoding::Plain => (),
    }
    let mut response = Response::Finished(Finished {
        result,
        output: protocol::display_field(output, layout.compact_output)?,
        logs,
    });
    let frame = match io.stage_frame(phase, &response) {
        Ok(frame) => {
            if matches!(layout.encoding, Encoding::Compact | Encoding::Plain) {
                anyhow::ensure!(frame.len() == layout.len + 4, "unexpected Steel frame size");
            }
            frame
        },
        // Root setup precedes guest execution. Keep its typed error and the
        // codec's standalone overflow fallback, even with a smaller codec.
        Err(FrameError::PayloadTooLarge { max_payload_len }) if prefix.is_none() => {
            let Response::Finished(finished) = &mut response else {
                unreachable!()
            };
            anyhow::ensure!(
                matches!(finished.result, Arm::Err(FinishedError::Setup { .. }))
                    && layout.legacy > max_payload_len,
                "unexpected Steel frame size"
            );
            finished.result = Arm::Err(FinishedError::Message(FINISHED_LIMIT_MESSAGE.into()));
            io.stage_frame(Phase::Fallback, &response)
                .map_err(|error| frame_error(error, Phase::Fallback))?
        },
        Err(error) => return Err(frame_error(error, phase)),
    };
    drop(response);
    let mut output = io.output();
    if let Some(prefix) = prefix {
        output
            .write_all(&prefix)
            .context("write Steel worker response")?;
    }
    output
        .write_all(&frame)
        .context("write Steel worker response")?;
    output.flush().context("flush Steel worker response")
}

fn install_root(
    runtime: &mut Runtime,
    sources: &mut Option<SourceRoot>,
    params: SourceParams,
) -> Result<()> {
    anyhow::ensure!(
        sources.is_none(),
        "Steel plugin source root is already initialized"
    );
    let root = SourceRoot::file(&params.entry, params.repository_root.as_deref())?
        .with_location(params.location);
    // Cloning the confined handle can fail. Commit both identities before
    // preparation so a later Eval can recover from a guest or import error.
    runtime.set_source_identity(&root)?;
    *sources = Some(root);
    Ok(())
}

fn execute(
    runtime: &mut Runtime,
    operation: Operation,
    sources: Option<&mut SourceRoot>,
) -> Result<Output> {
    let mut result = LifecycleResult::default();
    match operation {
        Operation::Eval { source, path, .. } => {
            let output = match (sources, path.as_deref()) {
                (Some(root), None) => runtime.eval_with_source_root(&source, root)?,
                (Some(root), path) => runtime.eval_rooted(&source, root, path)?,
                (None, path) => runtime.eval_with_path(&source, path)?,
            };
            return Ok(Output::Eval(output));
        },
        Operation::Metadata(metadata) => {
            runtime.set_server_metadata(metadata)?;
            return Ok(Output::Unit);
        },
        Operation::Value(name) => return runtime.value(&name).map(Output::Value),
        Operation::Invoke(name, arguments) => {
            return runtime.invoke(&name, arguments).map(Output::Value)
        },
        Operation::Describe { configuration } => {
            return runtime
                .invoke("yinz-pane-declared?", vec![configuration])
                .map(Output::Value)
        },
        Operation::DescribeNames => {
            return runtime
                .invoke("yinz-worker-names", vec![])
                .map(Output::Value)
        },
        Operation::BindWorker(name) => return runtime.bind_worker(name).map(Output::Value),
        Operation::WorkerMessage { name, payload } => {
            return runtime.worker_message(name, payload).map(Output::Value)
        },
        Operation::WorkerEvent(event) => return runtime.worker_event(event).map(Output::Value),
        Operation::Load(configuration) => {
            result.render_requested = load(
                runtime,
                Load {
                    configuration,
                    initial_render: false,
                },
            )?;
        },
        Operation::LoadWithRender(configuration) => {
            result.render_requested = load(
                runtime,
                Load {
                    configuration,
                    initial_render: true,
                },
            )?;
        },
        Operation::Update(event) => result.render_requested = runtime.update(event)?,
        Operation::Pipe(message) => result.render_requested = runtime.pipe(message)?,
        Operation::Palette(message) => result.render_requested = runtime.palette(message)?,
        Operation::Web(request) => result.render_requested = runtime.web(request)?,
        Operation::Render(rows, columns) => result.frame = Some(runtime.render(rows, columns)?),
        Operation::Tick => {
            result.render_requested =
                runtime.invoke("yinz-async-poll", vec![])? == Value::Bool(true)
        },
        Operation::RetireClient(actor) => {
            runtime.invoke("yinz-async-retire", vec![actor.into_sdk()])?;
        },
        Operation::PermissionResult { id, result: answer } => {
            let answer =
                serde_json::to_value(answer).context("encoding Steel permission result")?;
            result.render_requested = runtime
                .invoke("yinz-async-permission", vec![id.into(), answer])?
                == Value::Bool(true);
        },
        Operation::Unload => runtime.unload()?,
        Operation::UnloadStatus => {
            result.unloaded =
                Some(runtime.invoke("yinz-async-unloaded", vec![])? == Value::Bool(true))
        },
        Operation::Cancel => {
            runtime.invoke("yinz-async-cancel", vec![])?;
        },
    }
    // Polling here would consume redraws from deferred render settlement.
    result.loaded = runtime.value("%async-loaded")? == Value::Bool(true);
    if result.frame.is_some() {
        Output::render(result)
    } else {
        Ok(Output::Lifecycle(result))
    }
}

fn load(runtime: &mut Runtime, load: Load) -> Result<bool> {
    runtime.load(load.configuration)?;
    if load.initial_render {
        // Runtime::load discarded the poll result. Leave this request for the host's initial tick.
        runtime.invoke("yinz-request-render", vec![])?;
    }
    Ok(load.initial_render)
}

#[doc(hidden)]
pub fn confine_process() -> Result<()> {
    #[cfg(target_os = "linux")]
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0) } != 0 {
        return Err(io::Error::last_os_error()).context("disable Steel worker core dumps");
    }
    // No server descriptors survive into the interpreter, including sockets without CLOEXEC.
    #[cfg(target_os = "linux")]
    let closed = unsafe { libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 0u32) } == 0;
    #[cfg(not(target_os = "linux"))]
    let closed = false;
    if !closed {
        let maximum = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        anyhow::ensure!(maximum >= 0, "cannot determine worker descriptor limit");
        for fd in 3..maximum {
            unsafe {
                libc::close(fd as libc::c_int);
            }
        }
    }
    for (resource, amount) in [
        // macOS rejects this cap when existing mappings already exceed it.
        #[cfg(not(target_os = "macos"))]
        (libc::RLIMIT_AS, 1024 * 1024 * 1024),
        (libc::RLIMIT_STACK, 64 * 1024 * 1024),
        (libc::RLIMIT_CORE, 0),
    ] {
        let mut previous = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(resource, &mut previous) } != 0 {
            return Err(io::Error::last_os_error()).context("read Steel worker resource limit");
        }
        let amount = amount.min(previous.rlim_max);
        let limit = libc::rlimit {
            rlim_cur: amount,
            rlim_max: amount,
        };
        if unsafe { libc::setrlimit(resource, &limit) } != 0 {
            return Err(io::Error::last_os_error()).context("set Steel worker resource limit");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "../unit/worker_server.rs"]
pub(super) mod tests;
