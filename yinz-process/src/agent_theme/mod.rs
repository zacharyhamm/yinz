//! Resolve in the background on the execution host, with the original invocation.
//! No provider configuration or environment is retained in pane metadata.
mod child;
mod claude;
pub mod detected;
pub use child::{exit_status, AgentChild};
mod codex;

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    io::{IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::theme::*;

pub struct LaunchContext {
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<OsString, OsString>,
    pub cwd: PathBuf,
    pub target: ExecutionTarget,
}

#[derive(Clone, Copy, Debug)]
pub enum ExecutionTarget {
    Local,
    Remote,
    Sandbox,
}

impl LaunchContext {
    pub fn current(executable: &Path, arguments: &[String]) -> Result<Self> {
        Ok(Self {
            executable: executable.to_owned(),
            arguments: arguments.to_vec(),
            environment: std::env::vars_os().collect(),
            cwd: std::env::current_dir().context("resolve agent working directory")?,
            target: if std::env::var_os("YINZ_REMOTE_PANE_TOKEN").is_some() {
                ExecutionTarget::Remote
            } else if std::env::var_os("YINZ_BUBBLEWRAP").is_some() {
                ExecutionTarget::Sandbox
            } else {
                ExecutionTarget::Local
            },
        })
    }
    fn command(&self) -> Command {
        let mut command = Command::new(&self.executable);
        command
            .env_clear()
            .envs(&self.environment)
            .current_dir(&self.cwd);
        command
    }
    fn home(&self) -> Result<PathBuf> {
        self.environment
            .get(OsStr::new("HOME"))
            .map(PathBuf::from)
            .context("agent HOME is unavailable")
    }
}

/// What a provider module verified: how its `--version` output names a release, the release
/// its descriptor follows.
struct Provider {
    /// The release a whole `--version` line names, when the line identifies this provider.
    version: fn(&str) -> Option<&str>,
    verified: &'static str,
}

pub fn resolve(provider: &str, context: &LaunchContext) -> Option<AgentThemeSnapshot> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start agent theme resolver")
        .map_err(|error| log::warn!("{error:#}"))
        .ok()?;
    runtime.block_on(resolve_async(provider, context, None))
}

type CodexConfigReader = Box<
    dyn FnOnce(PathBuf, bool) -> futures_util::future::BoxFuture<'static, Result<serde_json::Value>>
        + Send,
>;

async fn resolve_async(
    provider: &str,
    context: &LaunchContext,
    backend: Option<CodexConfigReader>,
) -> Option<AgentThemeSnapshot> {
    let descriptor = match provider {
        "claude" => claude::PROVIDER,
        "codex" => codex::PROVIDER,
        _ => return None,
    };
    let mut snapshot = AgentThemeSnapshot::pending(provider);
    let mut version_note = None;
    let result = async {
        let mut command = context.command();
        command.arg("--version");
        let output = bounded_output(command, Duration::from_secs(3)).await?;
        // Wrapper notices may precede the version line, and the capture limit can split a
        // character. Only the identifying line matters, and its version is ASCII-filtered.
        let output = String::from_utf8_lossy(&output);
        // Identify the provider, not the release: later releases are assumed to keep the
        // configuration and theme formats, and resolution fails when they can't be read.
        // A notice that merely mentions a release, such as an update offer, doesn't match.
        snapshot.provider_version = output
            .lines()
            .find_map(|line| (descriptor.version)(line.trim()))
            .with_context(|| {
                format!("agent version output does not identify a {provider} release")
            })?
            .to_owned();
        if snapshot.provider_version != descriptor.verified {
            version_note = Some(format!(
                "descriptor verified against {}, running {}",
                descriptor.verified, snapshot.provider_version
            ));
        }
        if provider == "codex" {
            codex::resolve(context, &mut snapshot, backend).await
        } else {
            claude::resolve(context, &mut snapshot)
        }
    }
    .await;
    if let Err(error) = result {
        snapshot.definitions.clear();
        snapshot.availability = Availability::Unavailable(format!("{error:#}"));
    }
    // Resolvers never report success as available, so the note always extends a detail.
    if let (Some(note), Availability::Partial(detail) | Availability::Unavailable(detail)) =
        (version_note, &mut snapshot.availability)
    {
        *detail = format!("{detail}; {note}");
    }
    snapshot.finish();
    Some(snapshot)
}

mod launch;
pub use launch::LaunchGuard;
const MANAGED_PARENT: &str = "YINZ_THEME_LAUNCHER_PID";

fn supervisor_socket(sockets: &Path) -> Option<PathBuf> {
    let reference = std::env::var("YINZ_AGENT_THEME_REF")
        .or_else(|_| std::env::var("YINZ_PANE_REF"))
        .ok()?;
    (reference.len() == 12 && reference.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| crate::pty_host::protocol::socket_path(sockets, &reference.into()))
}

/// Reports are ordered on the named listener. A status reply adds no delivery
/// guarantee (the host applies the event before writing it). Never wait for one.
async fn retain(event: &AgentThemeEvent, socket: &Path, pause: bool) -> Result<()> {
    use crate::pty_host::protocol::{self, ServerToHostMsg};
    use tokio::io::AsyncWriteExt;
    if serde_json::to_vec(event)
        .context("encode agent palette")?
        .len()
        > MAX_SNAPSHOT_BYTES
    {
        bail!("agent theme event exceeds metadata limit");
    }
    let report = if pause {
        ServerToHostMsg::PauseAgentTheme(event.launch_id.clone())
    } else if event
        .snapshot
        .as_ref()
        .is_some_and(|s| !s.is_detection_pending())
    {
        ServerToHostMsg::ResolveAgentTheme(event.clone())
    } else {
        ServerToHostMsg::AgentTheme(event.clone())
    };
    let mut frame = Vec::new();
    protocol::write_msg(&mut frame, &report).context("encode source palette")?;
    tokio::time::timeout(Duration::from_millis(100), async {
        let mut stream = tokio::net::UnixStream::connect(socket)
            .await
            .context("connect theme supervisor")?;
        stream
            .write_all(&frame)
            .await
            .context("retain source palette")
    })
    .await
    .context("theme report timed out")?
}

/// A release identifier, never arbitrary output from a custom executable.
fn release(token: &str) -> Option<&str> {
    let token = token.strip_prefix('v').unwrap_or(token);
    (token.len() <= 64
        && token.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)))
    .then_some(token)
}

/// Only for expendable theme readers. Wrappers can wait for helpers which
/// inherit stdout and would otherwise outlive cancellation of the wrapper.
pub struct ProbeChild(tokio::process::Child);

impl ProbeChild {
    pub fn take_streams(
        &mut self,
    ) -> Result<(tokio::process::ChildStdin, tokio::process::ChildStdout)> {
        let stdin = self.0.stdin.take().context("open theme probe stdin")?;
        let stdout = self.0.stdout.take().context("open theme probe stdout")?;
        Ok((stdin, stdout))
    }

    pub fn spawn(command: &mut tokio::process::Command) -> Result<Self> {
        command
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map(Self)
            .context("start theme probe process group")
    }
}

impl Drop for ProbeChild {
    fn drop(&mut self) {
        // An unreaped child reserves its pid. Never signal a reused group
        // after a successful wait, or the launcher's own process group.
        if let Some(pid) = self.0.id() {
            // The group may have exited already.
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

async fn bounded_output(command: Command, timeout: Duration) -> Result<Vec<u8>> {
    // A regular temporary file avoids pipe backpressure and bounds the bytes we read into memory.
    let output = tempfile::tempfile().context("create agent version capture")?;
    let mut child = ProbeChild::spawn(
        tokio::process::Command::from(command)
            .stdin(Stdio::null())
            .stdout(output.try_clone().context("clone version capture")?)
            .stderr(Stdio::null()),
    )?;
    let status = tokio::time::timeout(timeout, child.0.wait())
        .await
        .context("agent version query timed out")?
        .context("query agent version")?;
    if !status.success() {
        bail!("agent version query failed");
    }
    use std::io::{Seek, SeekFrom};
    let mut output = output;
    output
        .seek(SeekFrom::Start(0))
        .context("rewind version capture")?;
    let mut bytes = Vec::new();
    output
        .take(64 * 1024)
        .read_to_end(&mut bytes)
        .context("read agent version")?;
    Ok(bytes)
}

// A FIFO in a project must not park the resolver (or the launcher at teardown).
fn open_config(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other(
            "agent theme configuration is not a regular file",
        ));
    }
    Ok(file)
}

fn read_json(path: &Path) -> Result<Option<serde_json::Value>> {
    let file = match open_config(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open agent theme configuration"),
    };
    // serde_json's reader otherwise issues one syscall per byte of Claude's global preferences.
    let mut bytes = Vec::new();
    file.take(1024 * 1024)
        .read_to_end(&mut bytes)
        .context("read agent theme configuration")?;
    serde_json::from_slice(&bytes)
        .context("parse agent theme configuration")
        .map(Some)
}

fn terminal_defaults(definitions: &mut Vec<Definition>) {
    for (channel, role) in [
        (Channel::Foreground, Role::Foreground),
        (Channel::Background, Role::Background),
    ] {
        definitions.push(Definition {
            token: "terminal.default".into(),
            channel,
            color: SourceColor::Default,
            pair: None,
            target: Some(role.into()),
        });
    }
}

fn color(value: &str) -> Option<SourceColor> {
    if let Some(hex) = value.strip_prefix('#') {
        let expanded = if hex.len() == 3 {
            hex.chars().flat_map(|c| [c, c]).collect::<String>()
        } else {
            hex.to_owned()
        };
        if expanded.len() != 6 || !expanded.is_ascii() {
            return None;
        }
        return Some(SourceColor::Rgb(
            u8::from_str_radix(&expanded[0..2], 16).ok()?,
            u8::from_str_radix(&expanded[2..4], 16).ok()?,
            u8::from_str_radix(&expanded[4..6], 16).ok()?,
        ));
    }
    if let Some(rgb) = value.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let channels = rgb
            .split(',')
            .map(|s| s.trim().parse::<u8>().ok())
            .collect::<Option<Vec<_>>>()?;
        return match channels.as_slice() {
            [r, g, b] => Some(SourceColor::Rgb(*r, *g, *b)),
            _ => None,
        };
    }
    if let Some(index) = value
        .strip_prefix("ansi256(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return index.parse().ok().map(SourceColor::Index);
    }
    let name = value.strip_prefix("ansi:")?;
    [
        "black",
        "red",
        "green",
        "yellow",
        "blue",
        "magenta",
        "cyan",
        "white",
        "blackBright",
        "redBright",
        "greenBright",
        "yellowBright",
        "blueBright",
        "magentaBright",
        "cyanBright",
        "whiteBright",
    ]
    .iter()
    .position(|c| *c == name)
    .map(|index| SourceColor::Index(index as u8))
}

#[cfg(test)]
#[path = "unit/resolver_tests.rs"]
mod tests;

/// Preserve provider stdio and arguments, with palette lifetime tied to the child.
pub fn launch(provider: &str, program: &Path, arguments: &[String], sockets: &Path) -> Result<i32> {
    let status = {
        let theme = LaunchGuard::start(provider, program, arguments, sockets);
        let mut child = theme.spawn(Command::new(program).args(arguments))?;
        child.wait()?
    };
    Ok(exit_status(status))
}
