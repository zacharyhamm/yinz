//! Explicitly invoked installed Scheme tests. Guest code never runs in the caller process.
pub use session::BuiltinSession;
mod session;
mod steel;

#[cfg(test)]
#[path = "unit/discovery.rs"]
mod discovery;

use crate::compilation_worker as worker;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use yinz_plugin_authoring::worker::PLUGIN_TEST_WORKER_ARG as ARG;
use yinz_runtime::errors::prelude::*;
use yinz_types::{
    authoring::{PluginTestKind, PluginTestOptions, PluginTestReport, PluginTestResult},
    data::PermissionType,
    input::plugins::MANIFEST_NAME,
};

const OUTPUT_LIMIT: usize = 32 * 1024;

trait TestPaths {
    fn native(&self) -> bool {
        false
    }
    fn entry_path(&self) -> Result<PathBuf>;
    fn resolve_test_path(&self, path: &str) -> Result<String>;
}

pub fn binary() -> Result<PathBuf> {
    std::env::var_os("YINZ_COMPILATION_WORKER")
        .map(PathBuf::from)
        .or_else(|| yinz_runtime::own_binary::server_binary().cloned())
        .or_else(|| std::env::current_exe().ok())
        .context("locate installed yinz")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Case {
    name: String,
    #[serde(default)]
    options: CaseOptions,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseOptions {
    #[serde(default)]
    grants: Vec<PermissionType>,
}
#[derive(Serialize, Deserialize)]
struct Request {
    path: PathBuf,
    root: PathBuf,
    index: Option<usize>,
    case: Option<Case>,
    session: Option<PathBuf>,
    journal: Option<PathBuf>,
    manifest: Option<PreparedManifest>,
}

/// Sequential by design. A subprocess bounds registration, type checking, and each case.
/// `allowed` is the API caller's authority; the CLI supplies `None`.
pub fn run(
    data_dir: &Path,
    path: &Path,
    options: &PluginTestOptions,
    allowed: Option<&[PermissionType]>,
    cancel: &AtomicBool,
) -> Result<PluginTestReport> {
    TestRunners::default().run(data_dir, path, options, allowed, cancel)
}

pub fn run_named(
    data_dir: &Path,
    dir: &Path,
    name: &str,
    options: &PluginTestOptions,
    allowed: Option<&[PermissionType]>,
    cancel: &AtomicBool,
) -> Result<PluginTestReport> {
    TestRunners::default().run_named(data_dir, dir, name, options, allowed, cancel)
}

#[derive(Default)]
pub struct TestRunners<'a> {
    pub table: Option<&'a yinz_config::config::PluginRunners>,
    pub config_error: Option<&'a str>,
}

impl TestRunners<'_> {
    pub fn run_named(
        &self,
        data_dir: &Path,
        dir: &Path,
        name: &str,
        options: &PluginTestOptions,
        allowed: Option<&[PermissionType]>,
        cancel: &AtomicBool,
    ) -> Result<PluginTestReport> {
        use yinz_runtime::builtins::{lookup, Destination};
        let name = name.trim();
        if let Some(builtin) = lookup(name) {
            anyhow::ensure!(
                builtin.destination != Destination::Sdk
                    || !yinz_runtime::builtins::BUILTIN_PLUGIN_NAMES.contains(&name),
                "yinz:{name} has no installed tests, so there is nothing to run. \
                 docs/PLUGIN_TESTING.md describes the source tree tests that cover it"
            );
            let path = match builtin.destination {
                Destination::Steel => yinz_steel_builtins::builtin_path(data_dir, name)?,
                Destination::Sdk => {
                    anyhow::ensure!(
                        options.kind != PluginTestKind::Unit,
                        "cannot test yinz:{name}: SDK builtin has no Scheme source for unit tests"
                    );
                    let driver = data_dir
                        .join("plugins/builtins")
                        .join(format!("{name}.integration.test.scm"));
                    let driver = yinz_steel_builtins::source_path(&driver)?;
                    anyhow::ensure!(
                        driver.is_file() && !driver.is_symlink(),
                        "expected a regular SDK integration driver without symlinks at {}",
                        driver.display()
                    );
                    driver
                },
            };
            return self.run(data_dir, &path, options, allowed, cancel);
        }
        let path = named_target(dir, name).map_err(|error| match self.config_error {
            Some(cause) => error.context(format!(
                "cannot resolve plugin name with invalid config ({cause}); try --file"
            )),
            None => error,
        })?;
        self.run_selection(data_dir, &path, Some((dir, name)), options, allowed, cancel)
    }

    pub fn run(
        &self,
        data_dir: &Path,
        path: &Path,
        options: &PluginTestOptions,
        allowed: Option<&[PermissionType]>,
        cancel: &AtomicBool,
    ) -> Result<PluginTestReport> {
        self.run_selection(data_dir, path, None, options, allowed, cancel)
    }

    fn run_selection(
        &self,
        data_dir: &Path,
        path: &Path,
        managed: Option<(&Path, &str)>,
        options: &PluginTestOptions,
        allowed: Option<&[PermissionType]>,
        cancel: &AtomicBool,
    ) -> Result<PluginTestReport> {
        use yinz_plugin_authoring::manifest;
        if options.timeout_ms == 0 || options.timeout_ms > 3_600_000 {
            bail!("timeout_ms must be between 1 and 3600000");
        }
        if path.is_symlink() {
            bail!("test selection refuses symlinks");
        }
        let path = path.canonicalize().context("resolve test selection")?;
        let root = if path.is_dir() {
            path.clone()
        } else {
            path.parent().context("test root")?.to_owned()
        };
        let mut files = Vec::new();
        let explicit = path.is_file() && path.file_name().is_some_and(|name| name == MANIFEST_NAME);
        if explicit {
            if options.kind == PluginTestKind::Unit {
                let detail = manifest::declaration(&path, None)
                    .map(|runner| format!("Manifest runner {runner:?}."))
                    .unwrap_or_else(|error| bounded_error(&error));
                let mut report = PluginTestReport::default();
                report.tests.push(failed(
                    path.display().to_string(),
                    options.kind,
                    anyhow!(
                        "Unit tests are Steel-only. Use the runner's native unit test command or, \
                         for Rust, yinz_plugin_sdk::testing::Harness. To verify declarations, run \
                         yinz plugins check --file ./plugin.kdl from the selected plugin directory. {detail}"
                    ),
                ));
                return Ok(report);
            }
            discover_manifest(&root, &mut files)?;
        } else {
            discover(&path, &root, options.kind, &mut files)?;
            // Keep offline runner diagnostics only when discovery found no Steel
            // unit suite. A sibling manifest must never hide an existing suite.
            if options.kind == PluginTestKind::Unit
                && !files
                    .iter()
                    .any(|file| selected_suite_kind(file, options.kind).is_some())
            {
                if path.is_dir() {
                    let target = path.join(MANIFEST_NAME);
                    if target.try_exists()? || target.is_symlink() {
                        manifest::require_scheme(&target, None, "test")?;
                    }
                } else if let Some((dir, name)) = managed {
                    let target = manifest::managed(dir, name, false)?;
                    manifest::require_scheme(&target, None, "test")?;
                }
            }
        }
        files.sort();
        files.dedup();
        let mut report = PluginTestReport::default();
        let timeout = Duration::from_millis(options.timeout_ms);
        for path in files {
            if cancel.load(Ordering::Acquire) {
                report.tests.push(failed(
                    "cancelled".into(),
                    options.kind,
                    anyhow!("test run cancelled"),
                ));
                return Ok(report);
            }
            let Some(kind) = selected_suite_kind(&path, options.kind) else {
                continue;
            };
            let mut request = Request {
                path: path.clone(),
                root: root.clone(),
                index: None,
                case: None,
                session: None,
                journal: None,
                manifest: None,
            };
            let found = invoke(&request, timeout, cancel);
            let Discovery { cases, manifest } = match found
                .and_then(|value| serde_json::from_value(value).context("decode discovered tests"))
            {
                Ok(cases) => cases,
                Err(error) => {
                    report
                        .tests
                        .push(failed(path.display().to_string(), kind, error));
                    continue;
                },
            };
            request.manifest = manifest.map(|metadata| {
                metadata.and_then(|metadata| {
                    self.prepare(metadata, allowed)
                        .map_err(|error| bounded_error(&error))
                })
            });
            if report.tests.len() + cases.len() > 1000 {
                bail!("test selection exceeds 1000 cases");
            }
            // Case names are unique only within a suite. Keep the public name and
            // filter unchanged, including when the worker fails to return a result.
            let suite = (explicit || matches!(request.manifest, Some(Ok(_))))
                .then(|| format!("{}: ", path.strip_prefix(&root).unwrap_or(&path).display()));
            let case_failure = |name, error| {
                let mut test = failed(name, kind, error);
                if let (Some(prefix), Some(message)) = (&suite, &mut test.error) {
                    message.insert_str(0, prefix);
                }
                test
            };
            for (index, case) in cases.into_iter().enumerate() {
                if options
                    .filter
                    .as_ref()
                    .is_some_and(|filter| !case.name.contains(filter))
                {
                    continue;
                }
                if cancel.load(Ordering::Acquire) {
                    report
                        .tests
                        .push(case_failure(case.name, anyhow!("test run cancelled")));
                    return Ok(report);
                }
                if kind == PluginTestKind::Integration
                    && allowed
                        .is_some_and(|allowed| !allowed.contains(&PermissionType::RunActionsAsUser))
                {
                    report.tests.push(case_failure(case.name, anyhow!("integration session controls require RunActionsAsUser on the calling plugin")));
                    continue;
                }
                if allowed.is_some_and(|allowed| {
                    case.options
                        .grants
                        .iter()
                        .any(|grant| !allowed.contains(grant))
                }) {
                    report.tests.push(case_failure(
                        case.name,
                        anyhow!("test grants exceed the calling plugin's permissions"),
                    ));
                    continue;
                }
                if explicit && let Some(Err(error)) = &request.manifest {
                    report
                        .tests
                        .push(case_failure(case.name, anyhow!("{error}")));
                    continue;
                }
                let started = Instant::now();
                let owned = if kind == PluginTestKind::Integration {
                    Some(session::OwnedSession::new(data_dir, allowed)?)
                } else {
                    None
                };
                request.session = owned.as_ref().map(|session| session.root().to_owned());
                request.index = Some(index);
                request.case = Some(case.clone());
                let result = invoke(&request, timeout, cancel);
                let mut test = match result {
                    Ok(value) => serde_json::from_value(value).context("decode test result"),
                    Err(error) => Ok(failed(case.name, kind, error)),
                };
                if let Some(mut owned) = owned {
                    match &mut test {
                        Ok(test) => owned.finish(test, suite.as_deref(), cancel),
                        // The decoding error is reported; cleanup still observes cancellation.
                        Err(_) => drop(owned.shutdown(cancel)),
                    }
                }
                let mut test = test?;
                test.kind = kind;
                test.duration_ms = started.elapsed().as_millis() as u64;
                if let Some(error) = &mut test.error {
                    // Wait failures lead with the failed condition and screen, followed by logs.
                    // Keep that cause when the logs exceed the report's size limit.
                    error.truncate(error.floor_char_boundary(OUTPUT_LIMIT));
                }
                let text = std::mem::take(&mut test.output);
                append_bounded(&mut test.output, &text);
                report.tests.push(test);
            }
        }
        if report.tests.is_empty() {
            report.tests.push(failed(
                "discovery".into(),
                options.kind,
                anyhow!("no matching tests"),
            ));
        }
        Ok(report)
    }
}

fn failed(name: String, kind: PluginTestKind, error: anyhow::Error) -> PluginTestResult {
    PluginTestResult {
        name,
        kind,
        status: "failed".into(),
        duration_ms: 0,
        error: Some(format!("{error:#}").chars().take(8192).collect()),
        output: String::new(),
    }
}

fn selected_suite_kind(path: &Path, requested: PluginTestKind) -> Option<PluginTestKind> {
    let kind = if path
        .file_stem()
        .is_some_and(|stem| stem.to_string_lossy().ends_with(".integration.test"))
    {
        PluginTestKind::Integration
    } else {
        PluginTestKind::Unit
    };
    (requested == PluginTestKind::All || requested == kind).then_some(kind)
}

fn discover(path: &Path, root: &Path, kind: PluginTestKind, out: &mut Vec<PathBuf>) -> Result<()> {
    if out.len() >= 1000 {
        bail!("test selection exceeds 1000 files");
    }
    if path.is_symlink() {
        bail!("test discovery refuses symlinks: {}", path.display());
    }
    if path.is_dir() {
        for entry in std::fs::read_dir(path).context("list test directory")? {
            let entry = entry.context("read test directory entry")?;
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            discover(&entry.path(), root, kind, out)?;
        }
    } else if yinz_plugin_authoring::authoring::is_script_plugin(path)
        && path
            .file_stem()
            .is_some_and(|stem| stem.to_string_lossy().ends_with(".test"))
    {
        out.push(path.to_owned());
    } else if path.parent() == Some(root)
        && yinz_plugin_authoring::authoring::is_script_plugin(path)
    {
        let stem = path.file_stem().context("plugin stem")?.to_string_lossy();
        let extension = path
            .extension()
            .context("plugin extension")?
            .to_string_lossy();
        // The entry stem itself can end in .integration.
        for suffix in ["test", "integration.test"] {
            let adjacent = path.with_file_name(format!("{stem}.{suffix}.{extension}"));
            if selected_suite_kind(&adjacent, kind).is_none() {
                continue;
            }
            if adjacent.is_symlink() {
                bail!("test discovery refuses symlinks: {}", adjacent.display());
            }
            if adjacent.is_file() {
                out.push(adjacent);
            }
        }
    }
    Ok(())
}

fn invoke(request: &Request, timeout: Duration, cancel: &AtomicBool) -> Result<Value> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(binary()?);
    command
        .process_group(0)
        .arg(ARG)
        .arg(std::process::id().to_string());
    if let Some(root) = &request.session {
        session::environment(&mut command, root);
    }
    let journal = tempfile::NamedTempFile::new().context("create bounded test output journal")?;
    let mut input = serde_json::to_value(request).context("encode test request")?;
    input["journal"] = json!(journal.path());
    let input = serde_json::to_vec(&input).context("encode test request")?;
    anyhow::ensure!(
        input.len() <= yinz_ipc::MAX_IPC_FRAME_LEN,
        "test request exceeds frame limit"
    );
    let result = worker::exchange_cancel(&mut command, &input, timeout, Some(cancel));
    match (result, &request.case) {
        (Err(error), Some(case)) => {
            let mut test = failed(case.name.clone(), PluginTestKind::Unit, error);
            append_bounded(
                &mut test.output,
                &std::fs::read_to_string(journal.path()).unwrap_or_default(),
            );
            Ok(json!(test))
        },
        (result, _) => result,
    }
}

fn append_bounded(output: &mut String, text: &str) {
    output.push_str(text);
    if output.len() > OUTPUT_LIMIT {
        let mut start = output.len() - OUTPUT_LIMIT;
        while !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
    }
}

fn execute(request: Request) -> Result<Value> {
    crate::steel::confine_process().context("limit Scheme test worker resources")?;
    if request.index.is_some() {
        return steel::execute(request);
    }
    let manifest = request
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.ends_with(".integration.test.scm"))
        .map(|_| {
            read_manifest(request.path.with_file_name(MANIFEST_NAME))
                .map_err(|error| bounded_error(&error))
        });
    Ok(json!({"cases": steel::execute(request)?, "manifest": manifest}))
}

#[doc(hidden)]
pub fn run_worker() {
    if std::env::args_os().nth(1).as_deref() != Some(std::ffi::OsStr::new(ARG)) {
        return;
    }
    unsafe {
        close_fds::close_open_fds(3, &[]);
    }
    // The CLI's signal handlers cancel normally; also stop this process group if its
    // owner crashes. Compilation descendants belong to the same private group.
    let owner = std::env::args()
        .nth(2)
        .and_then(|pid| pid.parse::<libc::pid_t>().ok())
        .unwrap_or_else(|| unsafe { libc::getppid() });
    std::thread::spawn(move || loop {
        if unsafe { libc::getppid() } != owner {
            unsafe {
                if libc::getpgrp() == libc::getpid() {
                    libc::kill(-libc::getpgrp(), libc::SIGKILL);
                }
            }
            std::process::exit(1);
        }
        std::thread::sleep(Duration::from_millis(100));
    });
    let result = (|| -> Result<Value> {
        worker::disable_core_dumps()?;
        let mut input = Vec::new();
        std::io::stdin()
            .take((yinz_ipc::MAX_IPC_FRAME_LEN + 1) as u64)
            .read_to_end(&mut input)
            .context("read test request")?;
        if input.len() > yinz_ipc::MAX_IPC_FRAME_LEN {
            bail!("test request exceeds frame limit");
        }
        execute(serde_json::from_slice(&input).context("decode test request")?)
    })()
    .map_err(|error| format!("{error:#}"));
    let output = serde_json::to_vec(&result).expect("serialize test response");
    if std::io::stdout().write_all(&output).is_err() {
        std::process::exit(1);
    }
    std::process::exit(0);
}

type RunKey = (crate::PluginId, crate::ClientId, Option<u64>, String);
static RUNS: std::sync::LazyLock<std::sync::Mutex<BTreeMap<RunKey, std::sync::Arc<AtomicBool>>>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) fn cancel_instance(env: &crate::plugin_map::PluginEnv) {
    for ((plugin_id, client_id, generation, _), cancel) in RUNS.lock().unwrap().iter() {
        if (*plugin_id, *client_id, *generation) == (env.plugin_id, env.client_id, env.generation) {
            cancel.store(true, Ordering::Release);
        }
    }
}

pub(crate) fn cancel(env: &crate::plugin_map::PluginEnv, id: &str) {
    if let Some(cancel) =
        RUNS.lock()
            .unwrap()
            .get(&(env.plugin_id, env.client_id, env.generation, id.to_owned()))
    {
        cancel.store(true, Ordering::Release);
    }
}

pub(crate) fn start(
    env: &crate::plugin_map::PluginEnv,
    name: String,
    options: PluginTestOptions,
    request_id: String,
) -> Result<()> {
    if let Err(error) = start_run(env, name, options, request_id.clone()) {
        env.senders
            .send_plugin_event(
                env.plugin_id,
                env.client_id,
                env.generation,
                yinz_types::data::Event::CustomMessage(
                    format!("__yinz_plugin_test:{request_id}"),
                    serde_json::to_string(&Result::<PluginTestReport, String>::Err(format!(
                        "{error:#}"
                    )))?,
                ),
            )
            .context("deliver test startup failure")?;
    }
    Ok(())
}

fn start_run(
    env: &crate::plugin_map::PluginEnv,
    name: String,
    options: PluginTestOptions,
    request_id: String,
) -> Result<()> {
    if request_id.is_empty() || request_id.len() > 256 {
        bail!("test request ID must contain 1 to 256 bytes");
    }
    let data_dir = env.yinz_data_dir.clone();
    let dir = env
        .user_plugin_dir
        .clone()
        .or_else(|| env.paths.config().default_user_plugin_dir())
        .unwrap_or_default();
    let registry = env
        .current_registry
        .lock()
        .map_err(|_| anyhow!("runner registry unavailable"))?
        .clone();
    let key = (
        env.plugin_id,
        env.client_id,
        env.generation,
        request_id.clone(),
    );
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    {
        let mut runs = RUNS.lock().unwrap();
        if runs
            .keys()
            .any(|key| key.0 == env.plugin_id && key.1 == env.client_id)
        {
            bail!("a plugin test run is already active for this client");
        }
        runs.insert(key.clone(), cancel.clone());
    }
    let allowed = (!env.plugin_config.is_builtin()).then(|| {
        env.permissions
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default()
            .into_iter()
            .collect::<Vec<_>>()
    });
    let parent_cancel = env.cancel.clone();
    let sender = env.senders.clone();
    let done = std::sync::Arc::new(AtomicBool::new(false));
    let monitor_done = done.clone();
    let monitor_cancel = cancel.clone();
    yinz_bus::global_async_runtime::get_tokio_runtime().spawn(async move {
        while !monitor_done.load(Ordering::Acquire) {
            if parent_cancel.load(Ordering::Acquire) {
                monitor_cancel.store(true, Ordering::Release);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    std::thread::spawn(move || {
        let result = TestRunners {
            table: Some(&registry.0),
            config_error: None,
        }
        .run_named(
            &data_dir,
            &dir,
            &name,
            &options,
            allowed.as_deref(),
            &cancel,
        )
        .map_err(|error| format!("{error:#}"));
        done.store(true, Ordering::Release);
        RUNS.lock().unwrap().remove(&key);
        sender
            .send_plugin_event(
                key.0,
                key.1,
                key.2,
                yinz_types::data::Event::CustomMessage(
                    format!("__yinz_plugin_test:{request_id}"),
                    serde_json::to_string(&result).unwrap_or_default(),
                ),
            )
            .context("deliver plugin test result")
            .non_fatal();
    });
    Ok(())
}

#[cfg(test)]
fn fixture_data() -> tempfile::TempDir {
    let data = tempfile::tempdir().unwrap();
    yinz_steel_builtins::install(&yinz_steel_builtins::asset_dir(), data.path()).unwrap();
    data
}

/// Let the CLI reserve offline alias advice for names without a local test target.
pub fn has_managed_target(dir: &Path, name: &str) -> bool {
    // Explicit Scheme filenames resolve even when the file is missing. Check
    // the leaf without following links so discovery still diagnoses a link.
    named_target(dir, name).is_ok_and(|path| path.symlink_metadata().is_ok())
}

fn named_target(dir: &Path, name: &str) -> Result<PathBuf> {
    use std::fs::symlink_metadata;
    if dir.as_os_str().is_empty() {
        bail!("no plugin folder is configured; set user_plugin_dir or pass --config-dir");
    }
    let name = name.trim();
    let scheme = yinz_plugin_authoring::authoring::resolve_plugin_file(dir, name)
        .map_err(anyhow::Error::msg)?;
    if yinz_plugin_authoring::authoring::is_script_plugin(Path::new(name)) {
        return Ok(scheme);
    }
    match symlink_metadata(&scheme) {
        Ok(_) => return Ok(scheme),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {},
        Err(e) => return Err(e).context("inspect named Scheme plugin"),
    }
    // resolve_plugin_file has validated the trimmed components.
    let mut folder = dir.to_owned();
    for part in name.split('/') {
        folder.push(part);
        if folder.is_symlink() {
            bail!("manifest selection refuses symlinks: {}", folder.display());
        }
    }
    let path = folder.join(MANIFEST_NAME);
    let meta = symlink_metadata(&path)
        .with_context(|| format!("expected {} or {}", scheme.display(), path.display()))?;
    anyhow::ensure!(
        meta.is_file(),
        "expected regular manifest file (no symlinks): {}",
        path.display()
    );
    Ok(path)
}

fn discover_manifest(root: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(root).context("list manifest suites")? {
        let entry = entry.context("read manifest suite entry")?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with('.') && name.ends_with(".integration.test.scm") {
            let kind = entry.file_type().context("inspect manifest suite")?;
            anyhow::ensure!(
                !kind.is_symlink(),
                "test discovery refuses symlinks: {name}"
            );
            if kind.is_file() {
                anyhow::ensure!(files.len() < 1000, "test selection exceeds 1000 files");
                files.push(entry.path());
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct Discovery {
    cases: Vec<Case>,
    manifest: Option<std::result::Result<ManifestInfo, String>>,
}

#[derive(Serialize, Deserialize)]
struct ManifestInfo {
    path: PathBuf,
    runner: String,
    permissions: Vec<PermissionType>,
}

#[derive(Serialize, Deserialize)]
struct SessionManifest {
    url: String,
    fragment: String,
}

type PreparedManifest = std::result::Result<SessionManifest, String>;

fn bounded_error(error: &anyhow::Error) -> String {
    format!("{error:#}").chars().take(1024).collect()
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn read_manifest(path: PathBuf) -> Result<ManifestInfo> {
    let mut selection = yinz_config::plugins::ManifestSelection::new(path)?;
    let file = selection.read_file(None)?;
    Ok(ManifestInfo {
        path: selection.identity(),
        runner: selection.runner.context("missing manifest runner")?,
        permissions: file.manifest.permissions,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_manifest(_: PathBuf) -> Result<ManifestInfo> {
    bail!("manifest plugins are unsupported on this platform")
}

impl TestRunners<'_> {
    fn prepare(
        &self,
        info: ManifestInfo,
        allowed: Option<&[PermissionType]>,
    ) -> Result<SessionManifest> {
        check_manifest_permissions(&info.permissions, allowed)?;
        let url = url::Url::from_file_path(info.path)
            .map_err(|_| anyhow!("invalid manifest path"))?
            .to_string();
        let fragment = if info.runner == "exec" {
            String::new()
        } else {
            if let Some(error) = self.config_error {
                bail!("cannot load plugin_runners from config: {error}");
            }
            let runner = self
                .table
                .and_then(|table| table.get(&info.runner))
                .with_context(|| {
                    format!(
                        "unknown plugin runner {:?}; register it in plugin_runners",
                        info.runner
                    )
                })?;
            // Leave room for JSON escaping and the case in the same request.
            const MAX_FRAGMENT: usize = yinz_ipc::MAX_IPC_FRAME_LEN / 4;
            let bytes = std::iter::once(&runner.program)
                .chain(&runner.args)
                .chain(runner.env.keys())
                .chain(runner.env.values())
                .map(String::len)
                .sum::<usize>();
            anyhow::ensure!(
                bytes <= MAX_FRAGMENT,
                "plugin runner configuration exceeds test request limit"
            );
            let text = yinz_config::config::Config::test_runner_fragment(&info.runner, runner);
            anyhow::ensure!(
                text.len() <= MAX_FRAGMENT,
                "plugin runner configuration exceeds test request limit"
            );
            text
        };
        Ok(SessionManifest { url, fragment })
    }
}

// Set only in the dedicated test-server process. An empty list still imposes a ceiling.
static SERVER_CEILING: std::sync::OnceLock<Vec<PermissionType>> = std::sync::OnceLock::new();
const MAX_CEILING: usize = 8192;

#[doc(hidden)]
pub fn init_server_ceiling(mut args: impl Iterator<Item = String>) -> Result<()> {
    if let Some(input) = args.next() {
        anyhow::ensure!(
            input.len() <= MAX_CEILING && args.next().is_none(),
            "invalid permission list"
        );
        let permissions = serde_json::from_str(&input).context("decode caller permissions")?;
        SERVER_CEILING
            .set(permissions)
            .map_err(|_| anyhow!("caller permissions already set"))?;
    }
    Ok(())
}

pub(crate) fn server_ceiling() -> Option<&'static [PermissionType]> {
    SERVER_CEILING.get().map(Vec::as_slice)
}

pub(crate) fn check_manifest_permissions(
    grants: &[PermissionType],
    allowed: Option<&[PermissionType]>,
) -> Result<()> {
    if let Some(allowed) = allowed
        && let Some(missing) = grants.iter().find(|grant| !allowed.contains(grant))
    {
        bail!("manifest grants exceed the calling plugin's permissions: {missing:?}");
    }
    Ok(())
}
