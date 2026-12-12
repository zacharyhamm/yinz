//! Supervised v1 client. Only the Steel launch recipe can offer a private extension.
pub use super::super::{check_output, Actor, Entry, LifecycleResult};
use super::*;
pub use super::{EvalError, Initialization, LogBuffer, Outcome};
use anyhow::ensure;
use std::{ffi::OsString, os::unix::process::CommandExt, path::PathBuf};
use yinz_plugin_protocol::v1 as v;

pub struct SteelLaunch {
    command: Command,
    image: Option<Arc<VerifiedImage>>,
}

impl SteelLaunch {
    pub fn prepare(launch: Launch<'_>) -> Result<Self> {
        let (mut command, image) = match launch {
            Launch::Strict(path) => (Command::new(path), None),
            Launch::VerifiedImage(image) => (Command::new(image.checked_path()?), Some(image)),
        };
        command.arg(ARG);
        Ok(Self { command, image })
    }

    fn native(&self) -> bool {
        self.image.is_some()
    }
    #[cfg(feature = "test-support")]
    pub fn inspect(&self) -> (&Command, Option<&Arc<VerifiedImage>>, v::Hello) {
        (
            &self.command,
            self.image.as_ref(),
            v::Hello::new(self.native()),
        )
    }

    pub fn start(
        self,
        cancel: Cancellation,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<WorkerRuntime> {
        if let Some(image) = &self.image {
            ensure!(
                self.command.get_program() == image.checked_path()?,
                "worker image changed"
            );
        }
        let native = self.native();
        let mut runtime = WorkerRuntime::launch_exact(self.command, native, cancel, host, sink)?;
        runtime.image = self.image;
        Ok(runtime)
    }
}

pub struct Client(WorkerRuntime);

pub struct Payload {
    pub root: PathBuf,
    pub entry: Option<PathBuf>,
    pub runner: Value,
}

impl Client {
    pub fn steel(runtime: WorkerRuntime) -> Self {
        Self(runtime)
    }

    pub fn command(
        program: &Path,
        args: &[OsString],
        root: &Path,
        cancel: Cancellation,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        ensure!(root.is_absolute(), "runner root must be absolute");
        let mut command = Command::new(program);
        command.args(args).current_dir(root);
        // SAFETY: only mark descriptors close-on-exec in the forked child.
        // In particular, leave the exec error pipe usable until exec succeeds.
        unsafe {
            command.pre_exec(|| {
                close_fds::set_fds_cloexec(3, &[]);
                Ok(())
            });
        }
        let mut runtime = WorkerRuntime::launch_exact(command, false, cancel, host, sink)?;
        runtime.ordinary = true;
        Ok(Self(runtime))
    }
    pub fn ready(&self) -> Option<&v::Ready> {
        self.0.ready()
    }
    pub fn interruption_handle(&self) -> InterruptHandle {
        self.0.interruption_handle()
    }
    pub fn group(&mut self) -> Group<'_> {
        Group(self.0.group())
    }

    #[cfg(feature = "test-support")]
    pub fn test_runtime(&mut self) -> &mut WorkerRuntime {
        &mut self.0
    }
}
impl WorkerRuntime {
    #[cfg(all(
        feature = "test-support",
        any(target_os = "linux", target_os = "macos")
    ))]
    pub fn reaped_status(
        &self,
    ) -> impl Fn() -> Option<std::process::ExitStatus> + Send + Sync + use<> {
        let process = Arc::downgrade(&self.process);
        move || process.upgrade()?.0.reaped_status()
    }
}

/// One capture and actor delivery scope, closed on every return by the inner guard.
pub struct Group<'a>(super::Group<'a>);
impl<'a> Group<'a> {
    pub fn steel(&mut self) -> Result<&mut super::Group<'a>> {
        ensure!(!self.0.ordinary, "Steel extension unavailable");
        Ok(&mut self.0)
    }
    pub fn bind_worker(&mut self, name: String) -> Result<Outcome<LifecycleResult>> {
        self.0.bind_worker(name)
    }
    #[cfg(feature = "test-support")]
    pub fn ordinary(&self) -> bool {
        self.0.ordinary
    }
    #[cfg(feature = "test-support")]
    pub fn binding_pending(&self) -> bool {
        self.0.binding.is_some()
    }
    #[cfg(feature = "test-support")]
    pub fn test_runtime(&mut self) -> &mut WorkerRuntime {
        &mut self.0
    }

    pub fn initialize(
        &mut self,
        identity: Initialization,
        payload: Payload,
    ) -> Result<Outcome<(), EvalError>> {
        let runtime = &mut self.0;
        let deadline = runtime.now() + DEADLINE;
        ensure!(
            runtime.ordinary && !runtime.failed,
            "invalid runner initialization"
        );
        let state = runtime.wire.clone().context("missing runner handshake")?;
        let init = v::Initialize {
            exchange_id: state.next_id()?,
            plugin: identity.plugin,
            role: identity.role,
            server: identity.server,
            entry: payload.entry,
            root: payload.root,
            runner: payload.runner,
        };
        runtime.initialize_staged(state, init, deadline)
    }

    pub fn call(
        &mut self,
        entry: Option<Entry>,
        operation: v::Operation,
    ) -> Result<Outcome<LifecycleResult>> {
        let runtime = &mut self.0;
        let render = matches!(operation, v::Operation::Render(_));
        let status = matches!(operation, v::Operation::UnloadStatus);
        ensure!(
            !matches!(
                operation,
                v::Operation::Describe(_) | v::Operation::DescribeNames | v::Operation::Eval(_)
            ),
            "expected a lifecycle operation"
        );
        if !runtime.ordinary {
            let result = runtime.scoped_request(operation.into(), false, entry)?;
            return Ok(if render {
                result
                    .ordinary()
                    .map_result(|r| r.and_then(Output::into_render))
            } else {
                result.lifecycle(status)
            });
        }
        let deadline = runtime.now() + DEADLINE;
        ensure!(!runtime.failed, "retired runner");
        runtime.admit_process()?;
        let charges = runtime.group.unwrap_or_default();
        let state = runtime.wire.clone().context("missing runner handshake")?;
        let (entry, actor) = match entry {
            None => (v::Entry::Enter, None),
            Some(Entry::Enter(actor)) => (v::Entry::Enter, Some(actor)),
            Some(Entry::Restore(actor)) => (v::Entry::Restore, Some(actor)),
        };
        let call = v::Call {
            exchange_id: state.next_id().inspect_err(|_| runtime.poison())?,
            generation: state.generation().context("runner has not initialized")?,
            group: if charges.completed {
                v::Group::Continue
            } else {
                v::Group::Start
            },
            operation,
            entry,
            actor,
        };
        let kind = if render {
            ResultKind::Render
        } else {
            ResultKind::Lifecycle
        };
        Ok(runtime
            .submit_call(state, call, deadline, kind, charges)?
            .ordinary()
            .map_result(|r| match r? {
                Output::Lifecycle(state) => Ok(state),
                _ => bail!("expected lifecycle result"),
            }))
    }
}

impl Charges {
    // Session already checked grant, role, result shape and individual port bounds.
    // Account for the whole group without imposing Steel's private result grammar.
    pub(super) fn ordinary(
        &mut self,
        kind: ResultKind,
        f: v::Finished,
        limits: super::super::compat::Limits,
    ) -> Result<Outcome<Output, EvalError>> {
        let eval_limit = matches!(f.error_detail, Some(v::ErrorDetail::EvalLimit));
        let entry_failed = matches!(f.error_detail, Some(v::ErrorDetail::Entry));
        if kind == ResultKind::Render && !entry_failed {
            self.display = 0;
        }
        let output = f.output.into_text(limits.ports.display - self.display)?;
        self.display += output.len();
        let logs = super::super::compat::diagnostics(f.diagnostics, f.edit)?;
        let (logs, web) = self.charge_logs(logs, limits)?;
        let mut state = LifecycleResult {
            render_requested: f.render_requested,
            loaded: f.loaded,
            busy: f.busy.unwrap_or_default(),
            ..Default::default()
        };
        let result = match f.value {
            Ok(value) => {
                match value {
                    v::Value::Unit | v::Value::Unchanged => {},
                    v::Value::Status(s) => state.unloaded = Some(s.finished),
                    v::Value::Frame(text) => {
                        // The public frame codec has already bounded the result independently of display.
                        state.frame = Some(text);
                    },
                    _ => bail!("unexpected lifecycle result"),
                }
                Ok(Output::Lifecycle(state))
            },
            Err(message) => Err(match f.error_detail {
                Some(v::ErrorDetail::Setup(causes)) => FinishedError::Setup {
                    setup: message,
                    causes,
                }
                .into(),
                _ => EvalError::Evaluation(anyhow!(message)),
            }),
        };
        self.completed = true;
        Ok(Outcome {
            result,
            output,
            logs,
            web,
            entry_failed,
            eval_limit,
        })
    }
}
