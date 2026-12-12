use anyhow::{anyhow, Context, Result};
use serde_json::Value;
use std::{
    io::{self, Read, Write},
    sync::{Arc, Mutex},
};
use yinz_plugin_protocol::frame::FrameError;

use super::diagnostics::{Callback, Record};
use super::protocol::{
    frame_error, FinishedError, FrameIo, Load, Operation, Output, Phase, Request, Response,
    SourceParams,
};
use super::LifecycleResult;
use crate::{modules::SourceRoot, Runtime};

struct Stdio;

impl FrameIo for Stdio {
    fn input(&self) -> impl Read + '_ {
        io::stdin().lock()
    }

    fn output(&self) -> impl Write + '_ {
        io::stdout().lock()
    }
}

pub fn run_worker() -> Result<()> {
    confine_process().context("limit Steel worker resources")?;
    run(Stdio)
}

const FINISHED_LIMIT_MESSAGE: &str =
    "result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB";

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

impl<T: FrameIo> Transport<T> {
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
        self.io
            .write_frame(Phase::CallbackRequest, &request)
            .map_err(|error| self.callback_error(error, Phase::CallbackRequest))?;
        self.io
            .read_frame(Phase::CallbackReply)
            .map_err(|error| self.callback_error(error, Phase::CallbackReply))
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
    let mut runtime = Runtime::with_host(
        {
            let transport = Arc::clone(&transport);
            move |command| match transport.exchange(Response::HostCall(command))? {
                Request::HostReply(reply) => reply.map_err(|error| anyhow!(error)),
                _ => Err(anyhow!("expected Steel host reply")),
            }
        },
        true,
    )?;
    let mut sources = None;
    #[cfg(test)]
    transport.io.setup(&mut runtime);
    transport
        .io
        .write_frame(Phase::Ready, &Response::Finished(Ok(Output::Ready)))
        .map_err(|error| frame_error(error, Phase::Ready))?;
    loop {
        let request = transport
            .io
            .read_frame(Phase::Call)
            .map_err(|error| frame_error(error, Phase::Call))?;
        let Request::Call(mut operation) = request else {
            anyhow::bail!("unexpected Steel host reply")
        };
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
        let failure = transport
            .failure
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(failure) = failure {
            return Err(frame_error(failure.error, failure.phase));
        }
        // Give an earlier callback reservation failure priority even over
        // allocating the diagnostic for a failed operation.
        let response = Response::Finished(match result {
            Ok(executed) => executed.map_err(|error| FinishedError::Message(format!("{error:#}"))),
            Err(setup) => Err(FinishedError::setup(setup)),
        });
        let primary = transport.io.stage_frame(Phase::Finished, &response);
        drop(response);
        let frame = match primary {
            Ok(frame) => frame,
            Err(FrameError::PayloadTooLarge { .. }) => transport
                .io
                .stage_frame(
                    Phase::Fallback,
                    &Response::Finished(Err(FinishedError::Message(FINISHED_LIMIT_MESSAGE.into()))),
                )
                .map_err(|error| frame_error(error, Phase::Fallback))?,
            Err(error) => return Err(frame_error(error, Phase::Finished)),
        };
        let mut output = transport.io.output();
        output
            .write_all(&frame)
            .context("write Steel worker response")?;
        output.flush().context("flush Steel worker response")?;
    }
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
        Operation::Output => return runtime.take_output().map(Output::Text),
        Operation::Logs => return runtime.take_logs().map(Output::Text),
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
