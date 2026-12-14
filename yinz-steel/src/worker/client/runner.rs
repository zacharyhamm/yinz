//! Supervised v1 client. Only the Steel launch recipe can offer a private extension.
pub use super::super::{check_output, Actor, Entry, LifecycleResult};
use super::*;
pub use super::{EvalError, Initialization, LogBuffer, Outcome};
use anyhow::ensure;
use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr},
    io,
    os::unix::ffi::OsStrExt,
};
use std::{ffi::OsString, os::unix::process::CommandExt, path::PathBuf};
use yinz_plugin_protocol::v1 as v;

pub struct CommandLaunch<'a> {
    pub program: &'a Path,
    pub args: &'a [OsString],
    pub root: &'a Path,
    pub label: &'a str,
    pub id: String,
    pub overlay: BTreeMap<String, String>,
    pub inherited: BTreeMap<OsString, OsString>,
}

// Keep the immutable backing allocations alive through the pre_exec callback.
struct Strings {
    _storage: Vec<CString>,
    pointers: Vec<*const libc::c_char>,
}
// SAFETY: each pointer refers to an immutable CString owned by this same object,
// or is the null terminator. Moving the vector never relocates its allocations.
unsafe impl Send for Strings {}
unsafe impl Sync for Strings {}
impl Strings {
    fn new(values: impl Iterator<Item = OsString>) -> Result<Self> {
        let storage = values
            .map(|v| CString::new(v.as_bytes()))
            .collect::<Result<Vec<_>, _>>()
            .context("NUL in runner command or environment")?;
        let pointers = storage
            .iter()
            .map(|s| s.as_ptr())
            .chain(std::iter::once(std::ptr::null()))
            .collect();
        Ok(Self {
            _storage: storage,
            pointers,
        })
    }
    fn as_ptr(&self) -> *const *const libc::c_char {
        self.pointers.as_ptr()
    }
}

struct Candidates {
    direct: bool,
    paths: Vec<PathBuf>,
}

fn candidates(program: &Path, root: &Path, path: Option<&OsStr>) -> Candidates {
    // A single PATH entry still uses search error precedence.
    let direct = program.as_os_str().as_bytes().contains(&b'/');
    let paths = if direct {
        vec![root.join(program)]
    } else {
        std::env::split_paths(path.unwrap_or_else(|| OsStr::new("/usr/bin:/bin")))
            .map(|dir| root.join(dir).join(program))
            .collect()
    };
    Candidates { direct, paths }
}

fn search_error(prior: i32, next: i32) -> io::Result<i32> {
    match next {
        libc::ENOENT | libc::ENOTDIR => Ok(prior),
        libc::EACCES => Ok(next),
        other => Err(io::Error::from_raw_os_error(other)),
    }
}

impl CommandLaunch<'_> {
    fn prepare(mut self) -> Result<Command> {
        ensure!(self.root.is_absolute(), "runner root must be absolute");
        self.inherited
            .extend(self.overlay.into_iter().map(|(k, v)| (k.into(), v.into())));
        self.inherited
            .insert("YINZ_PLUGIN_ID".into(), self.id.into());
        self.inherited
            .insert("YINZ_PLUGIN_RUNNER".into(), self.label.into());
        let Candidates { direct, paths } = candidates(
            self.program,
            self.root,
            self.inherited
                .get(OsStr::new("PATH"))
                .map(|v| v.as_os_str()),
        );
        let paths = paths
            .into_iter()
            .map(|p| CString::new(p.as_os_str().as_bytes()))
            .collect::<Result<Vec<_>, _>>()
            .context("invalid executable path")?;
        let argv = Strings::new(
            std::iter::once(self.program.as_os_str().to_owned()).chain(self.args.iter().cloned()),
        )?;
        let envp = Strings::new(self.inherited.into_iter().map(|(mut key, value)| {
            key.push("=");
            key.push(value);
            key
        }))?;
        let mut command = Command::new(self.program);
        command.current_dir(self.root);
        // SAFETY: all allocation and path preparation happen in the parent. On success
        // execve never returns. Keep the spawn error pipe usable on every failure.
        unsafe {
            command.pre_exec(move || {
                close_fds::set_fds_cloexec(3, &[]);
                let mut error = libc::ENOENT;
                for path in &paths {
                    libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr());
                    let failure = io::Error::last_os_error();
                    if direct {
                        return Err(failure);
                    }
                    error = search_error(error, failure.raw_os_error().unwrap_or(libc::EIO))?;
                }
                Err(io::Error::from_raw_os_error(error))
            });
        }
        Ok(command)
    }
}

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
        let mut runtime =
            WorkerRuntime::launch_exact(self.command, native, None, cancel, host, sink)?;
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
    /// Observe an ordinary worker between callbacks without entering guest code.
    pub fn check_running(&self) -> Result<()> {
        ensure!(
            self.0.ordinary && !self.0.failed,
            "expected a live ordinary runner"
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            self.0
                .process
                .0
                .status()
                .map_err(|error| anyhow!("runner status: {error:?}"))
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        bail!("runner supervision unavailable")
    }

    pub fn steel(runtime: WorkerRuntime) -> Self {
        Self(runtime)
    }

    pub fn command(
        launch: CommandLaunch<'_>,
        cancel: Cancellation,
        host: impl FnMut(Option<Actor>, Option<String>, Value) -> Result<Value> + Send + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        let argv: Vec<_> = std::iter::once(launch.program.as_os_str())
            .chain(launch.args.iter().map(|a| a.as_os_str()))
            .collect();
        let tag = format!("runner {:?} command {argv:?}", launch.label);
        let command = launch
            .prepare()
            .with_context(|| format!("{tag} invalid command, stderr=<unavailable>"))?;
        WorkerRuntime::launch_exact(command, false, Some(&tag), cancel, host, sink).map(Self)
    }
    /// Consume a fresh ordinary client without granting access to lifecycle calls.
    pub fn probe(
        mut self,
        identity: Initialization,
        payload: Payload,
        configuration: Value,
        cancel: Cancellation,
    ) -> Result<bool> {
        let deadline = self
            .0
            .startup_deadline
            .context("missing startup deadline")?;
        self.0.startup_cancel = Some(cancel);
        let mut group = self.group();
        group
            .initialize_until(identity, payload, deadline)
            .context("Initialize")?
            .result
            .map_err(EvalError::into_error)
            .context("Initialize")?;
        let runtime = &mut group.0;
        let state = runtime.wire.clone().context("missing runner handshake")?;
        let charges = runtime.group.unwrap_or_default();
        let call = v::Call {
            exchange_id: state.next_id()?,
            generation: state.generation().context("runner has not initialized")?,
            group: if charges.completed {
                v::Group::Continue
            } else {
                v::Group::Start
            },
            operation: v::Operation::Describe(v::Configuration { configuration }),
            entry: v::Entry::Enter,
            actor: None,
        };
        let output = runtime
            .submit_call(state, call, deadline, ResultKind::Value, charges)
            .context("Describe")?
            .ordinary()
            .result
            .context("Describe")?;
        let Output::Value(Value::Bool(pane)) = output else {
            bail!("Describe expected a boolean pane result")
        };
        Ok(pane)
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

    #[cfg(any(test, feature = "test-support"))]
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
        self.initialize_until(identity, payload, self.0.now() + DEADLINE)
    }

    fn initialize_until(
        &mut self,
        identity: Initialization,
        payload: Payload,
        deadline: Instant,
    ) -> Result<Outcome<(), EvalError>> {
        let runtime = &mut self.0;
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

    /// Actorless roster confirmation is independent of pane discovery.
    pub fn describe_names(&mut self) -> Result<Outcome<Vec<String>>> {
        let deadline = self.0.now() + DEADLINE;
        ensure!(self.0.ordinary, "expected an ordinary runner");
        self.0
            .ready()
            .context("missing runner handshake")?
            .require("describe-names")?;
        Ok(self
            .ordinary_call(
                None,
                v::Operation::DescribeNames,
                deadline,
                ResultKind::Value,
            )?
            .map_result(|r| match r? {
                // Keep admitted captures in the outcome even when the roster is fatal.
                Output::Value(value) => decode_names(value).inspect_err(|_| self.0.poison()),
                _ => bail!("expected worker names"),
            }))
    }

    /// Optional, actorless manifest discovery. Never grant callback authority.
    pub fn describe(&mut self, configuration: Value) -> Result<Outcome<bool>> {
        let deadline = self.0.now() + DEADLINE;
        ensure!(self.0.ordinary, "expected an ordinary runner");
        self.0
            .ready()
            .context("missing runner handshake")?
            .require("describe")?;
        let operation = v::Operation::Describe(v::Configuration { configuration });
        Ok(self
            .ordinary_call(None, operation, deadline, ResultKind::Value)?
            .map_result(|r| match r? {
                Output::Value(Value::Bool(value)) => Ok(value),
                _ => bail!("expected boolean pane declaration"),
            }))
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
        let kind = if render {
            ResultKind::Render
        } else {
            ResultKind::Lifecycle
        };
        Ok(self
            .ordinary_call(entry, operation, deadline, kind)?
            .map_result(|r| match r? {
                Output::Lifecycle(state) => Ok(state),
                _ => bail!("expected lifecycle result"),
            }))
    }
    fn ordinary_call(
        &mut self,
        entry: Option<Entry>,
        operation: v::Operation,
        deadline: Instant,
        kind: ResultKind,
    ) -> Result<Outcome<Output>> {
        let runtime = &mut self.0;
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
        Ok(runtime
            .submit_call(state, call, deadline, kind, charges)?
            .ordinary())
    }
}

fn decode_names(value: Value) -> Result<Vec<String>> {
    let names = value.as_array().context("expected worker names array")?;
    ensure!(names.len() <= 16, "more than 16 worker names");
    for (i, item) in names.iter().enumerate() {
        let name = item.as_str().context("expected worker name string")?;
        ensure!(
            (1..=128).contains(&name.len()),
            "worker name must be 1–128 UTF-8 bytes"
        );
        ensure!(!names[..i].contains(item), "duplicate worker name");
    }
    serde_json::from_value(value).context("decoding worker names")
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
            Ok(v::Value::Pane(pane)) if kind == ResultKind::Value => Ok(Output::Value(pane)),
            Ok(value) => {
                if kind == ResultKind::Value {
                    // Session matches the variant to the pending discovery operation.
                    match value {
                        v::Value::Pane(value @ Value::Bool(_)) => Ok(Output::Value(value)),
                        v::Value::Names(value) => Ok(Output::Value(value)),
                        _ => bail!("expected boolean pane declaration"),
                    }
                } else {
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
                }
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

#[cfg(feature = "test-support")]
type Retired = Box<dyn FnOnce(&WorkerRuntime)>;
#[cfg(feature = "test-support")]
type Probe = Box<dyn FnOnce(&mut WorkerRuntime, Instant, Instant) -> Retired>;
#[cfg(feature = "test-support")]
thread_local! {static START:std::cell::RefCell<Option<Probe>>=const{std::cell::RefCell::new(None)};}

#[cfg(feature = "test-support")]
pub fn with_startup_probe<T>(
    probe: impl FnOnce(&mut WorkerRuntime, Instant, Instant) -> Retired + 'static,
    run: impl FnOnce() -> T,
) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            START.take();
        }
    }
    assert!(START.replace(Some(Box::new(probe))).is_none());
    let _reset = Reset;
    run()
}
#[cfg(feature = "test-support")]
pub(super) fn startup_probe(
    runtime: &mut WorkerRuntime,
    start: Instant,
    deadline: Instant,
) -> Option<Retired> {
    START.take().map(|probe| probe(runtime, start, deadline))
}
#[cfg(all(
    feature = "test-support",
    any(target_os = "linux", target_os = "macos")
))]
impl WorkerRuntime {
    pub fn runner_pid(&self) -> u32 {
        self.process.0.inspect(|child| child.id())
    }
}

#[cfg(test)]
#[test]
fn plugin_runners_path_candidates() {
    let root = Path::new("/root");
    let program = Path::new("tool");
    let default = candidates(program, root, None);
    assert!(!default.direct);
    assert_eq!(
        default.paths,
        [Path::new("/usr/bin/tool"), Path::new("/bin/tool")]
    );
    for path in ["", "rel"] {
        let search = candidates(program, root, Some(OsStr::new(path)));
        assert!(!search.direct);
        assert_eq!(search.paths, [root.join(path).join(program)]);
    }
    for program in [Path::new("rel/tool"), Path::new("/bin/tool")] {
        let direct = candidates(program, root, Some(OsStr::new("other")));
        assert!(direct.direct);
        assert_eq!(direct.paths, [root.join(program)]);
    }
    let paths = candidates(program, root, Some(OsStr::from_bytes(b"rel::/\xff"))).paths;
    assert_eq!(paths[0], root.join("rel/tool"));
    assert_eq!(paths[1], root.join("tool"));
    assert_eq!(paths[2].as_os_str().as_bytes(), b"/\xff/tool");
    assert_eq!(
        search_error(libc::EACCES, libc::ENOENT).unwrap(),
        libc::EACCES
    );
    assert_eq!(
        search_error(libc::EACCES, libc::ENOEXEC)
            .unwrap_err()
            .raw_os_error(),
        Some(libc::ENOEXEC)
    );
}
