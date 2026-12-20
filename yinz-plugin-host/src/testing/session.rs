use super::*;
use std::{
    fs,
    io::{Seek, SeekFrom},
    os::unix::process::CommandExt,
    process::{Child, Stdio},
    sync::mpsc,
};
use yinz_ipc::{
    consts::ipc_connect,
    ipc::{
        ClientToServerMsg as ClientMsg, IpcRecv, IpcSenderWithContext,
        ServerToClientMsg as ServerMsg,
    },
};
use yinz_terminal::panes::grid::Grid;
use yinz_types::{
    input::{actions::Action, cli_assets::CliAssets},
    pane_size::Size,
};

#[cfg(test)]
#[path = "unit/session.rs"]
mod tests;

pub(super) fn environment(command: &mut Command, root: &Path) {
    // A whitelist also removes active-session identity, hooks, database URLs, and test overrides.
    let path = std::env::join_paths(std::iter::once(root.join("fixtures")).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap_or_default();
    command
        .env_clear()
        .env("PATH", path)
        .env("HOME", root.join("home"))
        .env("CODEX_HOME", root.join("home/.codex"))
        .env("CLAUDE_CONFIG_DIR", root.join("home/.claude"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("YINZ_TEST_CACHE_ROOT", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("TMPDIR", root.join("tmp"))
        .env("YINZ_SOCKET_DIR", root.join("sockets"))
        .env("YINZ_SESSION_NAME", "plugin-test")
        .env("PS1", "yinz-test> ")
        .env("SHELL", "/bin/sh")
        .env("TERM", "xterm-256color");
}

fn write_fixture_command(root: &Path, name: &str, script: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = root.join("fixtures").join(name);
    // Like write_warm_script in test support, pay macOS's first-exec cost before observation.
    fs::write(
        &path,
        format!("#!/bin/sh\n[ \"$YINZ_TEST_FIXTURE_WARMUP\" = 1 ] && exit 0\n{script}\n"),
    )
    .context("write fixture executable")?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
        .context("make fixture executable")?;
    let mut warm = Command::new(&path);
    environment(&mut warm, root);
    let status = warm
        .env("YINZ_TEST_FIXTURE_WARMUP", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("warm fixture executable")?;
    if !status.success() {
        bail!("fixture warmup failed: {status}");
    }
    Ok(())
}

fn session_socket(root: &Path) -> PathBuf {
    root.join("sockets")
        .join(yinz_runtime::consts::CLIENT_SERVER_CONTRACT_DIR.as_str())
        .join("plugin-test")
}

/// How long a disposable server may take to exit before it is killed as stuck.
///
/// These only bound a server that never exits; a healthy one returns as soon as it is reaped.
#[derive(Clone, Copy)]
struct ShutdownLimits {
    /// The server syncs its recovery acknowledgement to disk before it stops its workers, and a
    /// stalled disk can hold each sync for seconds.
    normal: Duration,
    /// Counts from the cancellation, or from the start of a shutdown that follows it. It never
    /// extends `normal`.
    cancelled: Duration,
}

const SHUTDOWN_LIMITS: ShutdownLimits = ShutdownLimits {
    normal: Duration::from_secs(30),
    cancelled: Duration::from_secs(5),
};

pub(super) struct OwnedSession {
    root: tempfile::TempDir,
    child: Child,
    stopped: bool,
}
impl OwnedSession {
    pub fn new(data_dir: &Path, allowed: Option<&[PermissionType]>) -> Result<Self> {
        // Short /tmp paths fit macOS's 104-byte Unix socket limit too.
        let root = tempfile::Builder::new()
            .prefix("ypt-")
            .tempdir_in("/tmp")
            .context("create integration test home")?;
        for dir in [
            "home", "config", "data", "cache", "runtime", "tmp", "sockets", "fixtures",
        ] {
            fs::create_dir(root.path().join(dir)).context("create test directory")?;
        }
        // Panel usage refreshes cannot contact the developer's Codex app server.
        // A case can replace this default with its own declared executable fixture.
        write_fixture_command(root.path(), "codex", "exit 1")?;
        fs::create_dir_all(
            session_socket(root.path())
                .parent()
                .context("test socket directory")?,
        )
        .context("create test socket directory")?;
        yinz_runtime::builtin_generation::copy_tree(
            &data_dir.join("plugins/builtins"),
            &root.path().join("data/yinz/plugins/builtins"),
        )?;
        let mut command = Command::new(binary()?);
        environment(&mut command, root.path());
        let ceiling = allowed
            .map(serde_json::to_string)
            .transpose()
            .context("encode caller permissions")?;
        anyhow::ensure!(
            ceiling.as_ref().is_none_or(|s| s.len() <= MAX_CEILING),
            "caller permission list too large"
        );
        let child = command
            .arg("--plugin-test-server")
            .arg(session_socket(root.path()))
            .args(ceiling)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(fs::File::create(root.path().join("server.log")).context("create server log")?)
            .spawn()
            .context("start disposable server")?;
        fs::write(root.path().join("server.pid"), child.id().to_string())
            .context("record owned server pid")?;
        Ok(Self {
            root,
            child,
            stopped: false,
        })
    }
    pub fn root(&self) -> &Path {
        self.root.path()
    }
    pub fn diagnostics(&self) -> String {
        let mut text = tail(&self.root.path().join("server.log"));
        append_bounded(&mut text, &tail(&self.root.path().join("diagnostics")));
        for path in log_files(&self.root.path().join("tmp")) {
            append_bounded(&mut text, &tail(&path));
        }
        append_bounded(
            &mut text,
            &format!("\nowned server pid: {}\n", self.child.id()),
        );
        text
    }
    pub fn finish(
        &mut self,
        test: &mut PluginTestResult,
        suite: Option<&str>,
        cancel: &AtomicBool,
    ) {
        let shutdown = self.shutdown(cancel);
        if let Some(prefix) = suite
            && (test.error.is_some() || shutdown.is_err())
        {
            test.error.get_or_insert_default().insert_str(0, prefix);
        }
        if let Err(error) = shutdown {
            test.status = "failed".into();
            let cleanup = format!("cleanup: {error:#}");
            let cause = test.error.get_or_insert_default();
            if !cause.is_empty() {
                // Keep the start of the assertion and reserve room for the exit status.
                cause.truncate(
                    cause.floor_char_boundary(OUTPUT_LIMIT.saturating_sub(cleanup.len() + 1)),
                );
                cause.push('\n');
            }
            cause.push_str(&cleanup);
        }
        if test.status != "passed" {
            append_bounded(&mut test.output, &self.diagnostics());
        }
    }

    /// Stops and reaps the server. Once `cancel` is set, a stuck server is killed sooner.
    pub fn shutdown(&mut self, cancel: &AtomicBool) -> Result<()> {
        self.shutdown_within(SHUTDOWN_LIMITS, cancel)
    }

    fn shutdown_within(&mut self, limits: ShutdownLimits, cancel: &AtomicBool) -> Result<()> {
        if self.stopped {
            return Ok(());
        }
        if let Some(status) = self.child.try_wait().context("reap test server")? {
            self.stopped = true;
            bail!("test server exited unexpectedly before shutdown with {status}");
        }
        let mut end = Instant::now() + limits.normal;
        let mut applied = format!("{:?}", limits.normal);
        let mut cancel_seen = false;
        let mut observe_cancel = || {
            if !cancel_seen && cancel.load(Ordering::Acquire) {
                cancel_seen = true;
                let cancelled_end = Instant::now() + limits.cancelled;
                if cancelled_end < end {
                    end = cancelled_end;
                    applied = format!("{:?} of cancellation", limits.cancelled);
                }
            }
            end
        };
        // A cancellation that came first counts from here, not from after the delivery below.
        observe_cancel();
        // A fixture error can precede listener startup. Retry connection within the same deadline.
        let deliver = || {
            ipc_connect(&session_socket(self.root.path()))
                .context("connect to owned test session for shutdown")
                .and_then(|stream| {
                    IpcSenderWithContext::<ClientMsg>::new(stream)
                        .send_client_msg(ClientMsg::KillSession)
                        .context("stop owned test session")
                })
        };
        let mut delivery = deliver();
        while Instant::now() < observe_cancel() {
            if let Some(status) = self.child.try_wait().context("reap test server")? {
                self.stopped = true;
                if !status.success() {
                    bail!("test server exited with {status}; shutdown IPC: {delivery:?}");
                }
                return delivery.with_context(|| {
                    format!("test server exited with {status} before shutdown delivery")
                });
            }
            std::thread::sleep(Duration::from_millis(10));
            if delivery.is_err() && Instant::now() < observe_cancel() {
                delivery = deliver();
            }
        }
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(self.child.id() as i32),
            nix::sys::signal::Signal::SIGKILL,
        );
        self.child.kill().context("kill unresponsive test server")?;
        self.child.wait().context("reap unresponsive test server")?;
        self.stopped = true;
        let delivery = delivery
            .err()
            .map(|error| format!("; shutdown IPC: {error:#}"))
            .unwrap_or_default();
        bail!("test server did not shut down within {applied}{delivery}")
    }
}
impl Drop for OwnedSession {
    fn drop(&mut self) {
        // Runs return through `shutdown` with their own flag; this covers a panic or early error.
        let _ = self.shutdown(&AtomicBool::new(false));
    }
}

fn tail(path: &Path) -> String {
    let read = || -> std::io::Result<String> {
        let mut file = fs::File::open(path)?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(OUTPUT_LIMIT as u64)))?;
        let mut bytes = Vec::new();
        file.take(OUTPUT_LIMIT as u64).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    read().unwrap_or_default()
}

fn log_files(root: &Path) -> Vec<PathBuf> {
    let mut paths = vec![];
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && !path.is_symlink() {
                paths.extend(log_files(&path));
            } else if path.file_name().is_some_and(|name| name == "yinz.log") {
                paths.push(path);
            }
        }
    }
    paths
}

impl SessionManifest {
    // Every session control feeds its location to the shell-expanding plugin parser.
    // It decodes URL escapes first, so quote literal dollars for shellexpand itself.
    fn parser_url(&self) -> String {
        self.url.replace('$', "$$")
    }
}

pub(super) struct Controller {
    pub(super) manifest: Option<PreparedManifest>,
    root: PathBuf,
    grants: Vec<PermissionType>,
    sender: Option<IpcSenderWithContext<ClientMsg>>,
    messages: Option<mpsc::Receiver<ServerMsg>>,
    grid: Grid,
    parser: vte::Parser,
    events: Vec<Value>,
    size: Size,
    rendered: bool,
    agent_requests: BTreeMap<u64, mpsc::Receiver<std::result::Result<Value, String>>>,
    next_agent_request: u64,
    auto_grant_permissions: bool,
    plugin_responses:
        BTreeMap<String, std::result::Result<yinz_types::cli::PluginResponse, String>>,
}
impl Controller {
    pub fn new(root: PathBuf, grants: Vec<PermissionType>) -> Self {
        Self {
            root,
            grants,
            manifest: None,
            sender: None,
            messages: None,
            grid: Grid::new(
                24,
                80,
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                false,
                false,
                true,
                true,
                false,
            ),
            parser: vte::Parser::new(),
            events: vec![],
            size: Size { rows: 24, cols: 80 },
            rendered: false,
            agent_requests: BTreeMap::new(),
            next_agent_request: 0,
            auto_grant_permissions: true,
            plugin_responses: BTreeMap::new(),
        }
    }
    fn send(&mut self, message: ClientMsg) -> Result<()> {
        self.sender
            .as_mut()
            .context("call session.start() first")?
            .send_client_msg(message)
    }
    fn action(&mut self, action: Action) -> Result<()> {
        self.send(ClientMsg::Action {
            action,
            terminal_id: None,
            client_id: None,
            is_cli_client: false,
        })
    }
    fn plugin_lifecycle(
        &mut self,
        operation: yinz_types::cli::PluginOperation,
        location: String,
        configuration: Option<BTreeMap<String, String>>,
    ) -> Result<Value> {
        let fallback = if location.starts_with("plugin_") {
            None
        } else {
            Some(
                yinz_runtime::plugin_location::run_plugin_or_alias_from_url(
                    &location, &None, None, None,
                )
                .map_err(anyhow::Error::msg)?
                .get_run_plugin()
                .context("test plugin location")?,
            )
        };
        let id = uuid::Uuid::new_v4().to_string();
        self.send(ClientMsg::PluginRequest {
            request_id: id.clone(),
            request: yinz_types::cli::PluginRequest {
                operation,
                target: Some(location),
                configuration,
                fallback,
                candidates: vec![],
                caller: None,
            },
        })?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            self.collect(true)?;
            if let Some(result) = self.plugin_responses.remove(&id) {
                return serde_json::to_value(result.map_err(anyhow::Error::msg)?)
                    .context("test lifecycle response");
            }
            if Instant::now() >= deadline {
                bail!("plugin lifecycle response timed out");
            }
        }
    }
    fn collect(&mut self, wait: bool) -> Result<()> {
        let receiver = self
            .messages
            .as_ref()
            .context("call session.start() first")?;
        let first = if wait {
            receiver.recv_timeout(Duration::from_millis(10)).ok()
        } else {
            receiver.try_recv().ok()
        };
        for message in first.into_iter().chain(receiver.try_iter()).take(1000) {
            match message {
                ServerMsg::PluginResponse { request_id, result } => {
                    self.plugin_responses.insert(request_id, result);
                },
                ServerMsg::Render { content } => {
                    self.parser.advance(&mut self.grid, content.as_bytes());
                    self.rendered = true;
                },
                ServerMsg::EventUpdate {
                    event_type,
                    event_json,
                } => {
                    if self.events.len() == 1000 {
                        self.events.remove(0);
                    }
                    self.events.push(json!({"type":event_type, "event":serde_json::from_str::<Value>(&event_json).unwrap_or(Value::Null)}));
                },
                ServerMsg::Exit { exit_reason } => bail!("test session exited: {exit_reason}"),
                _ => {},
            }
        }
        Ok(())
    }
    fn location(&self, path: &str, loader: &impl TestPaths) -> Result<String> {
        if let Some(prepared) = &self.manifest {
            let selected = loader.entry_path()?.with_file_name("plugin.kdl");
            let url = url::Url::from_file_path(&selected)
                .map_err(|_| anyhow!("invalid manifest path"))?;
            if path == "./plugin.kdl" || path == url.as_str() {
                let manifest = prepared.as_ref().map_err(|cause| anyhow!("{cause}"))?;
                anyhow::ensure!(
                    manifest.url == url.as_str()
                        && selected
                            .symlink_metadata()
                            .context("inspect sibling manifest")?
                            .is_file()
                        && selected
                            .canonicalize()
                            .context("resolve sibling manifest")?
                            == selected,
                    "expected the selected regular sibling plugin.kdl without symlinks"
                );
                return Ok(manifest.parser_url());
            }
        }
        if let Some(name) = path.strip_prefix("yinz:") {
            if yinz_runtime::builtins::lookup(name).is_some() {
                return Ok(path.to_owned());
            }
            bail!("integration test requires a registered builtin: {path}");
        }
        if loader.native() {
            bail!("expected registered builtin or prepared manifest: {path}");
        }
        if path.starts_with("git:") {
            let mut plugin = yinz_runtime::plugin_location::git_plugin_from_descriptor(path)
                .map_err(anyhow::Error::msg)?;
            let home = self
                .root
                .canonicalize()
                .context("resolve disposable session root")?
                .join("home");
            let repository = Path::new(&plugin.repo);
            anyhow::ensure!(
                plugin.is_local() && repository.is_absolute() && plugin.revision.is_none(),
                "test repository must be an absolute local directory without a revision"
            );
            let relative = repository
                .strip_prefix(&home)
                .context("test repository escapes the disposable home")?;
            anyhow::ensure!(
                !relative.as_os_str().is_empty()
                    && relative
                        .components()
                        .all(|part| matches!(part, std::path::Component::Normal(_))),
                "test repository must be a confined directory beneath the disposable home"
            );
            let target = repository.join(&plugin.entrypoint);
            let url = url::Url::from_file_path(&target)
                .map_err(|_| anyhow!("invalid test repository entrypoint"))?;
            let sources = super::steel::Sources {
                entry: target,
                root: home,
            };
            // Validate the original path before canonicalization can hide a symlink.
            sources.resolve_test_path(url.as_str())?;
            let canonical_repository = repository
                .canonicalize()
                .context("resolve test repository")?;
            anyhow::ensure!(
                canonical_repository != sources.root
                    && canonical_repository.starts_with(&sources.root),
                "test repository escapes the disposable home"
            );
            plugin.repo = canonical_repository
                .to_str()
                .context("test repository is not UTF-8")?
                .to_owned();
            return Ok(plugin.descriptor());
        }
        let location = path.split(['?', '#']).next().unwrap_or_default();
        if Path::new(location)
            .file_name()
            .is_some_and(|name| name == "plugin.kdl")
        {
            bail!("put the integration suite beside plugin.kdl and load ./plugin.kdl or its exact canonical file URL");
        }
        if let Ok(url) = url::Url::parse(path)
            && let Ok(target) = url.to_file_path()
        {
            let home = self
                .root
                .canonicalize()
                .context("resolve disposable session root")?
                .join("home");
            if target.starts_with(&home) {
                let sources = super::steel::Sources {
                    entry: target,
                    root: home,
                };
                return sources.resolve_test_path(path);
            }
        }
        loader.resolve_test_path(path)
    }

    pub(super) fn copy_plugin(
        &self,
        sources: &mut crate::steel::preparation::SourceRoot,
        destination: &str,
    ) -> Result<String> {
        let destination = Path::new(destination);
        anyhow::ensure!(
            !destination.as_os_str().is_empty()
                && destination
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_))),
            "plugin copy destination must stay inside the test home"
        );
        let home = self
            .root
            .canonicalize()
            .context("resolve disposable session root")?
            .join("home");
        let entry = crate::steel::preparation::copy_to(sources, &home, destination)?;
        let root = home.join(destination);
        Ok(yinz_types::input::git_plugin::GitPlugin {
            repo: root
                .to_str()
                .context("copied plugin root is not UTF-8")?
                .to_owned(),
            entrypoint: entry
                .strip_prefix(&root)
                .context("copied entrypoint escapes its root")?
                .to_owned(),
            revision: None,
        }
        .descriptor())
    }
    fn grant(&self, location: &str) -> Result<()> {
        if !self.auto_grant_permissions
            || matches!(&self.manifest, Some(Ok(manifest)) if manifest.parser_url() == location)
        {
            return Ok(());
        }
        let pid =
            fs::read_to_string(self.root.join("server.pid")).context("read owned server pid")?;
        let path = self
            .root
            .join("cache")
            .join(pid)
            .join("cache/permissions.kdl");
        fs::create_dir_all(path.parent().context("permission cache directory")?)
            .context("create test permission cache")?;
        let mut cache = yinz_config::permission::PermissionCache::from_path(path);
        let key = yinz_runtime::plugin_location::parse_plugin_location(location, None)
            .map_err(|error| anyhow!(error))?
            .to_string();
        cache.cache(key, self.grants.clone());
        cache.write_to_file().context("write isolated test grants")
    }
    fn actions(&mut self, text: &str) -> Result<()> {
        let doc: kdl::KdlDocument = text.parse().context("parse test action")?;
        for node in doc.nodes() {
            // These actions operate only on the owned session. Config, shell, remote-session,
            // and arbitrary plugin-loading actions must not bypass declared test grants.
            if ![
                "SwitchToMode",
                "CloseFocus",
                "NewPane",
                "MoveFocus",
                "Resize",
                "ToggleFloatingPanes",
                "ToggleFocusFullscreen",
                "GoToNextTab",
                "GoToPreviousTab",
                "NewTab",
                "CloseTab",
                "TogglePaneFrames",
                "NextPaneTab",
                "PreviousPaneTab",
                "FocusPaneTabs",
            ]
            .contains(&node.name().value())
            {
                bail!(
                    "unsupported test action {}; use the typed session controls",
                    node.name().value()
                );
            }
            if node.entries().iter().any(|entry| entry.name().is_some())
                || node.children().is_some()
            {
                bail!("test actions cannot supply configuration or commands");
            }
            let action = yinz_config::kdl::action::from_kdl((node, &Default::default()))
                .map_err(|error| anyhow!(error.to_string()))?;
            self.action(action)?;
        }
        Ok(())
    }
    pub fn diagnostics(&self, output: &str, pending: &str) {
        let mut text = format!("{output}\npending: {pending}\nrecent screen:\n");
        append_bounded(&mut text, &self.grid.dump_screen(false));
        let _ = fs::write(self.root.join("diagnostics"), text);
    }
    pub fn call(&mut self, op: &str, arg: Value, loader: &impl TestPaths) -> Result<Value> {
        match op {
            "fixture" => {
                if self.sender.is_some() {
                    bail!("create fixtures before session.start()");
                }
                let files: BTreeMap<String, String> =
                    serde_json::from_value(arg["files"].clone()).context("fixture files")?;
                let commands: BTreeMap<String, String> =
                    serde_json::from_value(arg["commands"].clone()).context("fixture commands")?;
                if !commands.is_empty() && !self.grants.contains(&PermissionType::RunCommands) {
                    bail!("executable fixtures require RunCommands");
                }
                if files
                    .iter()
                    .chain(commands.iter())
                    .map(|(name, text)| name.len() + text.len())
                    .sum::<usize>()
                    > 1_048_576
                {
                    bail!("fixtures exceed 1 MiB");
                }
                for (name, text) in files {
                    let path = Path::new(&name);
                    if name.is_empty()
                        || !path
                            .components()
                            .all(|part| matches!(part, std::path::Component::Normal(_)))
                    {
                        bail!("fixture path must stay inside the test home");
                    }
                    let path = self.root.join("home").join(path);
                    fs::create_dir_all(path.parent().context("fixture parent")?)
                        .context("create fixture directory")?;
                    fs::write(path, text).context("write fixture")?;
                }
                for (name, script) in commands {
                    if name.is_empty()
                        || !name
                            .bytes()
                            .all(|ch| ch.is_ascii_alphanumeric() || b"_-".contains(&ch))
                    {
                        bail!("fixture command requires a simple executable name");
                    }
                    write_fixture_command(&self.root, &name, &script)?;
                }
                return Ok(json!(self
                    .root
                    .join("home")
                    .canonicalize()
                    .context("canonical fixture home")?));
            },
            "start" => {
                self.auto_grant_permissions = arg["autoGrantPermissions"] != false;
                if self.sender.is_some() {
                    bail!("one session per integration test");
                }
                self.size = dimensions(&arg, self.size)?;
                self.grid.change_size(self.size.rows, self.size.cols);
                // Disposable sessions never recover metadata; do not schedule durable checkpoints.
                let detachable_panes = arg["detachablePanes"] == true;
                let mut config = format!(
                    "mouse_mode true\ndetachable_panes {detachable_panes}\nsession_serialization false\ndisable_session_metadata true\ndefault_shell \"/bin/sh\"\n"
                );
                let entry = loader.entry_path()?;
                config.push_str(&format!(
                    "user_plugin_dir {}\n",
                    quote(
                        &entry
                            .parent()
                            .context("test plugin directory")?
                            .display()
                            .to_string()
                    )
                ));
                config.push_str("hooks { ");
                for point in yinz_types::input::hooks::HookPoint::ALL {
                    let location = arg
                        .get("hooks")
                        .and_then(|hooks| hooks.get(point.as_str()))
                        .and_then(Value::as_str);
                    let location = location
                        .map(|path| self.location(path, loader))
                        .transpose()?
                        .unwrap_or_default();
                    if !location.is_empty() {
                        self.grant(&location)?;
                    }
                    config.push_str(&format!("{} {};", point.as_str(), quote(&location)));
                }
                config.push_str(" }\n");
                if let Some(hooks) = arg.get("hooks") {
                    for (point, path) in hooks.as_object().context("hooks must be an object")? {
                        let hook: yinz_types::input::hooks::HookPoint =
                            point.parse().map_err(|e| anyhow!("{e}"))?;
                        let _ = hook;
                        let location =
                            self.location(path.as_str().context("hook path")?, loader)?;
                        self.grant(&location)?;
                    }
                }
                config.push_str("load_plugins clear-defaults=true { ");
                if let Some(background) = arg.get("backgroundPlugins") {
                    for path in background
                        .as_array()
                        .context("backgroundPlugins must be an array")?
                    {
                        let location = self.location(
                            path.as_str()
                                .or_else(|| path["path"].as_str())
                                .context("background plugin path")?,
                            loader,
                        )?;
                        self.grant(&location)?;
                        let configuration: BTreeMap<String, String> = serde_json::from_value(
                            path.get("configuration").cloned().unwrap_or(json!({})),
                        )
                        .context("background plugin configuration")?;
                        let configuration = configuration
                            .iter()
                            .map(|(key, value)| format!("{} {};", quote(key), quote(value)))
                            .collect::<String>();
                        config.push_str(&format!("{} {{ {} }};", quote(&location), configuration));
                    }
                }
                config.push_str(" }\n");
                if let Some(Ok(manifest)) = &self.manifest {
                    config.push_str(&manifest.fragment);
                }
                yinz_config::config::Config::from_kdl(&config, None).map_err(|error| {
                    anyhow!(
                        "invalid disposable session config: {}",
                        error.diagnostic_message()
                    )
                })?;
                fs::write(self.root.join("config.kdl"), config).context("write test config")?;
                fs::write(self.root.join("layout.kdl"), "layout { pane; }")
                    .context("write test layout")?;
                let deadline = Instant::now() + Duration::from_secs(10);
                let stream = loop {
                    match ipc_connect(&session_socket(&self.root)) {
                        Ok(stream) => break stream,
                        Err(error) if Instant::now() >= deadline => {
                            return Err(error).context("connect test server")
                        },
                        Err(_) => std::thread::sleep(Duration::from_millis(10)),
                    }
                };
                let sender = IpcSenderWithContext::<ClientMsg>::new(stream);
                let mut receiver = sender
                    .get_receiver::<ServerMsg>()
                    .context("set up test session replies")?;
                let (tx, rx) = mpsc::sync_channel(1000);
                std::thread::spawn(move || {
                    while let Some((message, _)) = receiver.recv_server_msg().msg() {
                        if tx.send(message).is_err() {
                            break;
                        }
                    }
                });
                self.sender = Some(sender);
                self.messages = Some(rx);
                self.send(ClientMsg::FirstClientConnected {
                    cli_assets: CliAssets {
                        config_file_path: Some(self.root.join("config.kdl")),
                        config_dir: Some(self.root.join("config")),
                        data_dir: Some(self.root.join("data/yinz")),
                        layout: Some(yinz_types::data::LayoutInfo::File(
                            self.root.join("layout.kdl").display().to_string(),
                            Default::default(),
                        )),
                        terminal_window_size: self.size,
                        cwd: Some(self.root.join("home")),
                        ..Default::default()
                    },
                })?;
                // Event subscribers use their own connection and join the same queue below later.
                // Database fsyncs can delay the first render on a busy test host.
                let deadline = Instant::now() + Duration::from_secs(30);
                while !self.rendered {
                    self.collect(true)?;
                    if Instant::now() >= deadline {
                        bail!("test server did not render its initial layout");
                    }
                }
                self.send(ClientMsg::SubscribeToEvents {
                    options: Default::default(),
                    event_types: vec![],
                })?;
            },
            "load" => {
                let path = arg["path"].as_str().context("plugin path")?;
                let location = self.location(path, loader)?;
                if arg["autoGrantPermissions"] != false {
                    self.grant(&location)?;
                }
                let configuration: BTreeMap<String, String> =
                    serde_json::from_value(arg.get("configuration").cloned().unwrap_or(json!({})))
                        .context("plugin configuration")?;
                if arg["headless"] == true {
                    return self.plugin_lifecycle(
                        yinz_types::cli::PluginOperation::Start,
                        location,
                        Some(configuration),
                    );
                }
                let configuration = configuration
                    .iter()
                    .map(|(key, value)| format!("{} {};", quote(key), quote(value)))
                    .collect::<String>();
                let action = format!("LaunchPlugin {} {{ {} }}", quote(&location), configuration);
                let doc: kdl::KdlDocument = action.parse().context("plugin load action")?;
                for node in doc.nodes() {
                    self.action(
                        yinz_config::kdl::action::from_kdl((node, &Default::default()))
                            .map_err(|error| anyhow!(error.to_string()))?,
                    )?;
                }
            },
            "reload" | "stop" | "status" => {
                let path = arg["path"]
                    .as_str()
                    .or_else(|| arg.as_str())
                    .context("plugin path")?;
                let location = if path.starts_with("plugin_") {
                    path.to_owned()
                } else {
                    self.location(path, loader)?
                };
                let configuration = arg
                    .get("configuration")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .context("plugin configuration")?;
                let operation = match op {
                    "reload" => yinz_types::cli::PluginOperation::Reload,
                    "stop" => yinz_types::cli::PluginOperation::Stop,
                    _ => yinz_types::cli::PluginOperation::Inspect,
                };
                return self.plugin_lifecycle(operation, location, configuration);
            },
            "key" => {
                let key: yinz_types::keys::KeyWithModifier = arg
                    .as_str()
                    .context("key must be text")?
                    .parse()
                    .map_err(|error| anyhow!("{error}"))?;
                self.send(ClientMsg::Key {
                    raw_bytes: yinz_key_codec::keys::serialize_non_kitty(&key)
                        .context("key has no terminal encoding")?
                        .into_bytes(),
                    key,
                    is_kitty_keyboard_protocol: false,
                })?;
            },
            "text" => {
                for ch in arg.as_str().context("text must be a string")?.chars() {
                    self.send(ClientMsg::Key {
                        key: yinz_types::keys::KeyWithModifier::new(
                            yinz_types::keys::BareKey::Char(ch),
                        ),
                        raw_bytes: ch.to_string().into_bytes(),
                        is_kitty_keyboard_protocol: false,
                    })?;
                }
            },
            "mouse" => self.action(Action::MouseEvent {
                event: serde_json::from_value(arg).context("mouse event")?,
            })?,
            "resize" => {
                self.size = dimensions(&arg, self.size)?;
                self.grid.change_size(self.size.rows, self.size.cols);
                self.send(ClientMsg::TerminalResize {
                    new_size: self.size,
                })?;
            },
            "agent" => {
                use yinz_types::agent::control::AgentRequest;
                self.sender.as_ref().context("call session.start() first")?;
                if !self.grants.contains(&PermissionType::RunCommands) {
                    bail!("session.agent requires the declared RunCommands grant");
                }
                if self.agent_requests.len() >= 32 {
                    bail!("at most 32 test agent requests may be pending");
                }
                let request: AgentRequest =
                    serde_json::from_value(arg).context("test agent request")?;
                let remote_host = match &request {
                    AgentRequest::Spawn { remote_host, .. } => remote_host,
                    AgentRequest::Launch { request, .. } => &request.remote_host,
                    _ => &None,
                };
                if remote_host.is_some() {
                    bail!("test agent spawning is limited to the owned local session");
                }
                let timeout = match &request {
                    AgentRequest::Prompt { timeout_ms, .. }
                    | AgentRequest::Wait { timeout_ms, .. } => {
                        Duration::from_millis((*timeout_ms).min(3_600_000) + 2000)
                    },
                    _ => Duration::from_secs(30),
                };
                let socket = session_socket(&self.root);
                let (sender, receiver) = mpsc::channel();
                std::thread::spawn(move || {
                    let response = exchange(
                        &socket,
                        ClientMsg::AgentControl(request),
                        timeout,
                        |message| match message {
                            ServerMsg::AgentControl(response) => Some(
                                serde_json::to_value(response)
                                    .context("encode test agent response"),
                            ),
                            _ => None,
                        },
                    );
                    let _ = sender.send(response.map_err(|error| format!("{error:#}")));
                });
                let id = self.next_agent_request;
                self.next_agent_request += 1;
                self.agent_requests.insert(id, receiver);
                return Ok(json!(id));
            },
            "agent-poll" => {
                let id = arg.as_u64().context("test agent request id")?;
                let result = match self
                    .agent_requests
                    .get(&id)
                    .context("unknown test agent request")?
                    .try_recv()
                {
                    Ok(result) => result,
                    Err(mpsc::TryRecvError::Empty) => return Ok(Value::Null),
                    Err(mpsc::TryRecvError::Disconnected) => {
                        Err("test agent request disconnected".into())
                    },
                };
                self.agent_requests.remove(&id);
                return serde_json::to_value(result).context("encode test agent request result");
            },
            "report" => {
                use yinz_types::agent::{
                    hook_outcome,
                    report::{AgentReport, AgentReportState},
                    AgentEvent, AgentHook, HookOutcome,
                };
                use yinz_types::{internal_ids::ProcessId, pane_id::PaneId};
                self.sender.as_ref().context("call session.start() first")?;
                if !self.grants.contains(&PermissionType::RunCommands) {
                    bail!("session.report requires the declared RunCommands grant");
                }
                let pane: PaneId =
                    serde_json::from_value(arg["pane"].clone()).context("test report pane")?;
                let PaneId::Terminal(terminal) = pane else {
                    bail!("agent hooks require a terminal pane");
                };
                let kind = arg["kind"].as_str().context("test report agent kind")?;
                let hook: AgentHook =
                    serde_json::from_value(arg["hook"].clone()).context("test report hook")?;
                let state = match hook_outcome(kind, &hook) {
                    HookOutcome::Ended => AgentReportState::Clear,
                    HookOutcome::Reported(agent) => AgentReportState::Set(agent),
                    HookOutcome::Nothing => AgentReportState::Unchanged,
                };
                let report_id = uuid::Uuid::new_v4().to_string();
                let report = AgentReport {
                    report_id: report_id.clone(),
                    pane_id: pane,
                    state,
                    event: Some(AgentEvent::from_hook(
                        kind,
                        terminal,
                        &hook,
                        serde_json::to_string(&hook).context("encode test hook")?,
                    )),
                    trace: false,
                    process_id: ProcessId::new(std::process::id()),
                    kind: kind.into(),
                };
                yinz_agent_runtime::report::validate_report(&report)?;
                return exchange(
                    &session_socket(&self.root),
                    ClientMsg::AgentReport(report),
                    Duration::from_secs(5),
                    |message| match message {
                        ServerMsg::AgentReportAccepted {
                            report_id: received,
                        } if received == report_id => Some(Ok(Value::Null)),
                        _ => None,
                    },
                );
            },
            "action" => self.actions(arg.as_str().context("action must be KDL text")?)?,
            "screen" => {
                self.collect(false)?;
                return Ok(json!(self.grid.dump_screen(false)));
            },
            "events" => {
                self.collect(false)?;
                return Ok(json!(self.events));
            },
            "panes" => {
                self.collect(false)?;
                let panes = self
                    .events
                    .iter()
                    .rev()
                    .find_map(|event| event["event"].get("PaneUpdate"))
                    .and_then(|manifest| manifest["panes"].as_object());
                return Ok(json!(panes
                    .into_iter()
                    .flat_map(|panes| panes.values())
                    .filter_map(Value::as_array)
                    .flatten()
                    .collect::<Vec<_>>()));
            },
            "data" | "catalog" => {
                let store = yinz_storage::plugin_data_store::PluginDataStore::new(
                    &self.root.join("data/yinz"),
                );
                if op == "catalog" {
                    return serde_json::to_value(
                        store.catalog(None).map_err(|error| anyhow!(error))?,
                    )
                    .context("test data catalog");
                }
                let location =
                    self.location(arg["plugin"].as_str().context("data plugin")?, loader)?;
                let location =
                    yinz_runtime::plugin_location::parse_plugin_location(&location, None)
                        .map_err(|error| anyhow!(error))?;
                // Match production's existing private namespace serialization.
                let location = yinz_runtime::plugin_location::location_url(&location);
                let namespace =
                    yinz_storage::plugin_data_store::private_namespace(location.as_ref());
                let request = yinz_types::plugin_data::FetchRequest::entity(
                    arg["entity"].as_str().context("data entity")?,
                );
                return serde_json::to_value(
                    store
                        .fetch(&namespace, &request)
                        .map_err(|error| anyhow!(error))?,
                )
                .context("read test plugin data");
            },
            "logs" => {
                let mut output = String::new();
                for path in log_files(&self.root.join("tmp")) {
                    append_bounded(&mut output, &tail(&path));
                }
                return Ok(json!(output));
            },
            "poll" => self.collect(true)?,
            "rpc" => {
                for permission in [
                    PermissionType::ReadCliPipes,
                    PermissionType::MessageAndLaunchOtherPlugins,
                ] {
                    if !self.grants.contains(&permission) {
                        bail!("session.rpc requires the declared {permission:?} grant");
                    }
                }
                let target =
                    self.location(arg["plugin"].as_str().context("RPC plugin")?, loader)?;
                let timeout_ms = arg["timeoutMs"]
                    .as_u64()
                    .context("RPC timeout must be an integer")?;
                if !(1..=3_600_000).contains(&timeout_ms) {
                    bail!("RPC timeout must be between 1 and 3600000 milliseconds");
                }
                let path = self.root.join("rpc.scm");
                if !path.exists() {
                    fs::write(&path, include_str!("rpc.scm")).context("install RPC test client")?;
                }
                let location = format!(
                    "file:{}",
                    path.canonicalize()
                        .context("resolve RPC test client")?
                        .display()
                );
                self.grant(&location)?;
                let payload = json!({"pluginUrl":target,"name":arg["name"],"payload":arg["payload"],"timeoutMs":timeout_ms}).to_string();
                let reply = self.pipe(
                    &json!({"name":"test-rpc","payload":payload}),
                    Some(location),
                    Duration::from_millis(timeout_ms + 1000),
                )?;
                return serde_json::from_str::<std::result::Result<Value, String>>(
                    reply.as_str().context("RPC reply must be text")?,
                )
                .context("decode test RPC reply")?
                .map_err(|error| anyhow!(error));
            },
            "pipe" => {
                let plugin = arg
                    .get("plugin")
                    .and_then(Value::as_str)
                    .map(|path| self.location(path, loader))
                    .transpose()?;
                return self.pipe(&arg, plugin, Duration::from_secs(5));
            },
            _ => bail!("unknown session control {op}"),
        }
        Ok(Value::Null)
    }
    fn pipe(&self, arg: &Value, plugin: Option<String>, timeout: Duration) -> Result<Value> {
        let stream = ipc_connect(&session_socket(&self.root)).context("connect test pipe")?;
        let mut sender = IpcSenderWithContext::<ClientMsg>::new(stream);
        let mut receiver = sender
            .get_receiver::<ServerMsg>()
            .context("set up test pipe reply")?;
        receiver
            .set_recv_timeout(Some(timeout))
            .context("bound pipe reply")?;
        sender.send_client_msg(ClientMsg::Action {
            action: Action::CliPipe {
                focus_plugin: false,
                pipe_id: "test-pipe".into(),
                name: Some(arg["name"].as_str().context("pipe name")?.into()),
                payload: arg
                    .get("payload")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                args: Some(
                    serde_json::from_value(arg.get("args").cloned().unwrap_or(json!({})))
                        .context("pipe args")?,
                ),
                plugin,
                configuration: None,
                launch_new: false,
                skip_cache: false,
                floating: None,
                in_place: None,
                cwd: None,
                pane_title: None,
            },
            terminal_id: None,
            client_id: None,
            is_cli_client: true,
        })?;
        let mut output = String::new();
        while let Some((message, _)) = receiver.recv_server_msg().msg() {
            match message {
                ServerMsg::CliPipeOutput { output: text, .. } => append_bounded(&mut output, &text),
                ServerMsg::UnblockCliPipeInput { .. } => return Ok(json!(output)),
                ServerMsg::Exit { .. } => break,
                _ => {},
            }
        }
        if output.is_empty() {
            bail!("pipe ended without a reply");
        }
        Ok(json!(output))
    }
}
/// Use the real control/report IPC routes; replies never bypass screen ownership checks.
fn exchange(
    socket: &Path,
    message: ClientMsg,
    timeout: Duration,
    reply: impl Fn(ServerMsg) -> Option<Result<Value>>,
) -> Result<Value> {
    let stream = ipc_connect(socket).context("connect test agent client")?;
    let mut sender = IpcSenderWithContext::<ClientMsg>::new(stream);
    let mut receiver = sender
        .get_receiver::<ServerMsg>()
        .context("set up test agent reply")?;
    sender
        .send_client_msg(message)
        .context("send test agent request")?;
    let deadline = Instant::now() + timeout;
    let result = loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break Err(anyhow!("test agent request timed out"));
        }
        receiver
            .set_recv_timeout(Some(remaining))
            .context("bound test agent reply")?;
        match receiver.recv_server_msg() {
            IpcRecv::Msg(ServerMsg::LogError { lines }, _) => {
                break Err(anyhow!("{}", lines.join("\n")))
            },
            IpcRecv::Msg(ServerMsg::Exit { exit_reason }, _) => {
                break Err(anyhow!("test agent session exited: {exit_reason}"))
            },
            IpcRecv::Msg(message, _) => {
                if let Some(result) = reply(message) {
                    break result;
                }
            },
            IpcRecv::Eof | IpcRecv::Idle | IpcRecv::Malformed => {
                break Err(anyhow!("test agent request ended without a reply"))
            },
        }
    };
    sender
        .send_client_msg(ClientMsg::ClientExited)
        .context("disconnect test agent client")
        .non_fatal();
    result
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).expect("quote KDL string")
}
fn dimensions(value: &Value, default: Size) -> Result<Size> {
    let rows = value
        .get("rows")
        .map(|value| value.as_u64().context("rows must be an integer"))
        .transpose()?
        .unwrap_or(default.rows as u64);
    let cols = value
        .get("columns")
        .map(|value| value.as_u64().context("columns must be an integer"))
        .transpose()?
        .unwrap_or(default.cols as u64);
    if !(2..=500).contains(&rows) || !(2..=500).contains(&cols) {
        bail!("test dimensions must be between 2 and 500");
    }
    Ok(Size {
        rows: rows as usize,
        cols: cols as usize,
    })
}

pub(super) fn render_text(text: &str, rows: usize, cols: usize) -> Result<String> {
    if rows > 500 || cols > 500 || rows == 0 || cols == 0 {
        bail!("test render dimensions must be between 1 and 500");
    }
    let mut grid = Grid::new(
        rows,
        cols,
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        Default::default(),
        false,
        false,
        true,
        true,
        false,
    );
    vte::Parser::new().advance(&mut grid, text.as_bytes());
    Ok(grid.dump_screen(false))
}

/// Rust integration tests control the same disposable server as guest suites.
pub struct BuiltinSession {
    controller: Controller,
    server: OwnedSession,
}

struct NativePaths(PathBuf);

impl TestPaths for NativePaths {
    fn native(&self) -> bool {
        true
    }
    fn entry_path(&self) -> Result<PathBuf> {
        Ok(self.0.join("plugin.kdl"))
    }
    fn resolve_test_path(&self, _: &str) -> Result<String> {
        bail!("expected builtin or prepared manifest")
    }
}

impl BuiltinSession {
    pub fn new(data: &Path, grants: &[PermissionType]) -> Result<Self> {
        let server = OwnedSession::new(data, Some(grants))?;
        let root = server
            .root()
            .canonicalize()
            .context("resolve session home")?;
        Ok(Self {
            controller: Controller::new(root, grants.to_vec()),
            server,
        })
    }

    pub fn call(&mut self, op: &str, arg: Value) -> Result<Value> {
        let paths = NativePaths(self.controller.root.join("home"));
        if op == "start" && paths.entry_path()?.exists() {
            let info = read_manifest(paths.entry_path()?)?;
            self.controller.manifest = Some(Ok(
                TestRunners::default().prepare(info, Some(&self.controller.grants))?
            ));
        }
        self.controller
            .call(op, arg, &paths)
            .with_context(|| self.server.diagnostics())
    }

    pub fn diagnostics(&self) -> String {
        self.server.diagnostics()
    }
    pub fn shutdown(&mut self) -> Result<()> {
        self.server.shutdown(&AtomicBool::new(false))
    }
}
