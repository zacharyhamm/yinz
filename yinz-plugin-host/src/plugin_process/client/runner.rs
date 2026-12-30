//! Supervised public v1 runner.
use super::*;
pub use super::{check_output, Actor, Entry, LifecycleResult};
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

#[derive(Clone, Copy, Default)]
pub enum PostcardPolicy {
    #[default]
    Automatic,
    UnlessPipe,
    Json,
}

impl PostcardPolicy {
    pub(crate) fn parent(shared: bool) -> Self {
        // Only shared parents with pipe can register commands. Any worker
        // could use the original offer, where ReplyToCall is opaque JSON
        // (4 MiB vs 32 MiB replies). Keep the whole provider on JSON.
        if shared {
            Self::UnlessPipe
        } else {
            Self::Automatic
        }
    }

    // A named worker can reply on its parent's behalf regardless of its
    // own capabilities. Decide using the parent's Ready in that case.
    pub(crate) fn worker(self, parent: &v::Ready) -> Self {
        if self.offer(parent) {
            Self::Automatic
        } else {
            Self::Json
        }
    }

    pub(super) fn offer(self, ready: &v::Ready) -> bool {
        match self {
            Self::Automatic => true,
            Self::UnlessPipe => !ready.supports("pipe"),
            Self::Json => false,
        }
    }
}

pub struct CommandLaunch<'a> {
    pub program: &'a Path,
    pub args: &'a [OsString],
    pub root: &'a Path,
    pub label: &'a str,
    pub id: String,
    pub overlay: BTreeMap<String, String>,
    pub inherited: BTreeMap<OsString, OsString>,
    pub postcard: PostcardPolicy,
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

pub struct Client(WorkerRuntime);

pub struct Payload {
    pub root: PathBuf,
    pub entry: Option<PathBuf>,
    pub runner: Value,
}

impl Client {
    /// Observe an ordinary runner between callbacks without entering guest code.
    pub fn check_running(&self) -> Result<()> {
        ensure!(!self.0.failed, "expected a live ordinary runner");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use yinz_plugin_protocol::exchange::AttachedError;
            self.0.process.0.status().map_err(|error| match error {
                AttachedError::Exited(status) => RunnerExit::Status(status).into(),
                other => anyhow!("runner status: {other:?}"),
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        bail!("runner supervision unavailable")
    }

    pub fn command(
        launch: CommandLaunch<'_>,
        cancel: Cancellation,
        host: impl FnMut(Option<Actor>, Option<String>, PendingCommand<'_>) -> Result<Granted>
            + Send
            + 'static,
        sink: impl FnMut(&[u8]) -> std::io::Result<()> + Send + 'static,
    ) -> Result<Self> {
        let argv: Vec<_> = std::iter::once(launch.program.as_os_str())
            .chain(launch.args.iter().map(|a| a.as_os_str()))
            .collect();
        let tag = format!("runner {:?} command {argv:?}", launch.label);
        // Decide before applying the runner overlay. A child can opt out,
        // but cannot override the server's force-JSON policy.
        let postcard = if launch
            .inherited
            .get(OsStr::new(postcard::FORCE_JSON))
            .is_some_and(|value| value == "1")
        {
            PostcardPolicy::Json
        } else {
            launch.postcard
        };
        let command = launch
            .prepare()
            .with_context(|| format!("{tag} invalid command, stderr=<unavailable>"))?;
        WorkerRuntime::launch_exact(command, &tag, postcard, cancel, host, sink).map(Self)
    }
    /// Consume a fresh ordinary client without granting access to lifecycle calls.
    pub fn probe(
        mut self,
        identity: Initialization,
        payload: Payload,
        configuration: BTreeMap<String, String>,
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
        // Explicit offline discovery also probes runners that do not advertise
        // optional live pane confirmation. Keep the original startup budget.
        group
            .describe_until(configuration, deadline)
            .context("Describe")?
            .result
            .context("Describe")
    }
    pub fn codec(&self) -> &'static str {
        self.0.codec()
    }
    pub(in crate::plugin_process) fn wire_codec(&self) -> &postcard::Codec {
        &self.0.codec
    }
    pub fn typed_events(&self, worker: bool) -> bool {
        matches!(&self.0.codec,postcard::Codec::Postcard(selection) if selection.typed_events(worker))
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

    #[cfg(any(test, feature = "runner-tests"))]
    pub fn test_runtime(&mut self) -> &mut WorkerRuntime {
        &mut self.0
    }
}
impl WorkerRuntime {
    #[cfg(all(
        any(test, feature = "runner-tests"),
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
    pub(crate) fn check_output(&self, text: &str) -> Result<()> {
        match self.0.codec {
            postcard::Codec::Json => check_output(text),
            postcard::Codec::Postcard(_) => {
                ensure!(text.len() <= v::PORTS.display, "oversized runner display");
                Ok(())
            },
        }
    }
    pub fn bind_worker(&mut self) -> Result<Outcome<LifecycleResult>> {
        self.0.binding.take().context("missing Initialize binding")
    }
    #[cfg(test)]
    pub fn binding_pending(&self) -> bool {
        self.0.binding.is_some()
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
        ensure!(!runtime.failed, "invalid runner initialization");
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
    pub fn describe(&mut self, configuration: BTreeMap<String, String>) -> Result<Outcome<bool>> {
        let deadline = self.0.now() + DEADLINE;

        self.0
            .ready()
            .context("missing runner handshake")?
            .require("describe")?;
        self.describe_until(configuration, deadline)
    }

    fn describe_until(
        &mut self,
        configuration: BTreeMap<String, String>,
        deadline: Instant,
    ) -> Result<Outcome<bool>> {
        let operation = v::Operation::DescribeMap { configuration };
        Ok(self
            .ordinary_call(None, operation, deadline, ResultKind::Value)?
            .map_result(|r| match r? {
                Output::Value(v::Value::Pane(Value::Bool(value))) => Ok(value),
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

        ensure!(
            !matches!(
                operation,
                v::Operation::Describe(_) | v::Operation::DescribeNames
            ),
            "expected a lifecycle operation"
        );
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

fn decode_names(value: v::Value) -> Result<Vec<String>> {
    let names = match value {
        v::Value::WorkerNames(names) => names,
        v::Value::Names(value) => {
            let names = value.as_array().context("expected worker names array")?;
            ensure!(names.len() <= 16, "more than 16 worker names");
            ensure!(
                names.iter().all(Value::is_string),
                "expected worker name string"
            );
            serde_json::from_value(value).context("decoding worker names")?
        },
        _ => bail!("expected worker names"),
    };
    ensure!(names.len() <= 16, "more than 16 worker names");
    for (i, name) in names.iter().enumerate() {
        ensure!(
            (1..=128).contains(&name.len()),
            "worker name must be 1–128 UTF-8 bytes"
        );
        ensure!(!names[..i].contains(name), "duplicate worker name");
    }
    Ok(names)
}

impl Charges {
    // Session already checked grant, role, result shape and individual port bounds.
    pub(super) fn ordinary(
        &mut self,
        kind: ResultKind,
        f: v::Finished,
    ) -> Result<Outcome<Output, EvalError>> {
        let eval_limit = matches!(f.error_detail, Some(v::ErrorDetail::EvalLimit));
        let entry_failed = matches!(f.error_detail, Some(v::ErrorDetail::Entry));
        if kind == ResultKind::Render && !entry_failed {
            self.display = 0;
        }
        let output = f.output.into_text(v1::PORTS.display - self.display)?;
        self.display += output.len();
        let (logs, web) = self.charge_logs(f.diagnostics.into_text(v::PORTS.log)?, f.edit)?;
        let mut state = LifecycleResult {
            render_requested: f.render_requested,
            loaded: f.loaded,
            busy: f.busy.unwrap_or_default(),
            ..Default::default()
        };
        let result = match f.value {
            Ok(value) => {
                if kind == ResultKind::Value {
                    // Session matches the variant to the pending discovery operation.
                    match value {
                        v::Value::Pane(Value::Bool(_))
                        | v::Value::Names(_)
                        | v::Value::WorkerNames(_) => Ok(Output::Value(value)),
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
                Some(v::ErrorDetail::Setup(causes)) => EvalError::setup(message, causes),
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
#[cfg(test)]
type Retired = Box<dyn FnOnce(&WorkerRuntime)>;
#[cfg(test)]
type Probe = Box<dyn FnOnce(&mut WorkerRuntime, Instant, Instant) -> Retired>;
#[cfg(test)]
thread_local! {static START:std::cell::RefCell<Option<Probe>>=const{std::cell::RefCell::new(None)};}

#[cfg(test)]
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
#[cfg(test)]
pub(super) fn startup_probe(
    runtime: &mut WorkerRuntime,
    start: Instant,
    deadline: Instant,
) -> Option<Retired> {
    START.take().map(|probe| probe(runtime, start, deadline))
}
#[cfg(all(
    any(test, feature = "runner-tests"),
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
