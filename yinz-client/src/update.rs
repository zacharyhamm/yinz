//! Client-local update helpers and restart state. Downloads never run on the render thread.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};
use yinz_runtime::errors::prelude::*;
use yinz_types::{data::SessionConnection, update_client::*};

static INSTALLATION_PATH: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();

fn installation_path(
    cache: &std::sync::OnceLock<Result<PathBuf, String>>,
    resolve: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Result<PathBuf, String> {
    cache
        .get_or_init(|| {
            resolve()
                .and_then(std::fs::canonicalize)
                .map_err(|error| format!("locate client executable: {error}"))
        })
        .clone()
}

const MAX_HELPER_BYTES: u64 = 1024 * 1024;
const MAX_RESUME_BYTES: u64 = 4 * 1024 * 1024;
const MAX_REQUESTS: usize = 64;

type JobKey = (u64, String);

#[derive(PartialEq, Eq)]
enum Replay {
    AwaitingDelivery,
    Delivered,
    Evictable,
    Retired,
}

struct Job {
    request: ParticipantRequest,
    result: Option<Result<serde_json::Value, String>>,
    replay: Replay,
    receiver: Receiver<Result<serde_json::Value, String>>,
}

impl Job {
    fn reply(&self) -> Result<ClientReply> {
        match &self.result {
            Some(result) => result
                .clone()
                .map(ClientReply::Participant)
                .map_err(anyhow::Error::msg),
            None => Ok(ClientReply::Pending),
        }
    }

    // Apply the result exactly once, whether collected for a reply or to admit later work.
    fn collect(&mut self, published: &mut Option<String>) {
        if self.result.is_some() {
            return;
        }
        let result = match self.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(
                "update helper worker disconnected; inspect the operation journal before retrying"
                    .into(),
            ),
        };
        if result.is_ok() {
            match &self.request {
                ParticipantRequest::Publish { operation } => *published = Some(operation.clone()),
                ParticipantRequest::Rollback { operation, .. }
                    if published.as_ref() == Some(operation) =>
                {
                    *published = None
                },
                _ => {},
            }
        }
        self.result = Some(result);
    }
}

/// Captured once before installation replaces the on-disk executable.
pub struct Updates {
    executable: Result<PathBuf, String>,
    data_dir: Option<PathBuf>,
    jobs: BTreeMap<JobKey, Job>,
    published: Option<String>,
}

#[cfg(any(test, feature = "attachment-test-support"))]
thread_local! {
    // Count construction and successful launches on this dispatching thread.
    static TEST_COUNTS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

impl Updates {
    #[cfg(any(test, feature = "attachment-test-support"))]
    pub fn test_counts() -> (usize, usize) {
        TEST_COUNTS.get()
    }

    pub fn new(data_dir: Option<PathBuf>) -> Self {
        #[cfg(any(test, feature = "attachment-test-support"))]
        TEST_COUNTS.update(|(instances, jobs)| (instances + 1, jobs));
        Self {
            executable: installation_path(&INSTALLATION_PATH, std::env::current_exe),
            data_dir,
            jobs: BTreeMap::new(),
            published: None,
        }
    }

    #[cfg(feature = "attachment-test-support")]
    pub fn set_test_executable(&mut self, executable: PathBuf) {
        self.executable = Ok(executable);
    }

    fn settle_previous(&mut self) -> Result<()> {
        for job in self.jobs.values_mut() {
            job.collect(&mut self.published);
            anyhow::ensure!(
                job.result.is_some(),
                "another client update request is still running"
            );
        }
        self.jobs.retain(|_, job| job.replay != Replay::Retired);
        Ok(())
    }

    /// Stop retaining replies for a closed connection. Its running helper still owns
    /// the installation until the next admission collects and applies its result.
    pub fn retire(&mut self, owner: u64) {
        self.jobs.retain(|(id, _), job| {
            if *id != owner {
                return true;
            }
            job.collect(&mut self.published);
            job.replay = Replay::Retired;
            job.result.is_none()
        });
    }

    /// Write one correlated native reply. Only successful delivery of a terminal job
    /// result can release the owner's right to its first observation.
    pub fn reply_to(
        &mut self,
        owner: u64,
        request: Request,
        send: impl FnOnce(Reply) -> Result<()>,
    ) -> Result<()> {
        let dispatch = self.dispatch(
            owner,
            &request.token,
            request.request,
            Replay::AwaitingDelivery,
        );
        let result = match &dispatch {
            Ok(job) => job.reply().map_err(|error| format!("{error:#}")),
            Err(error) => Err(format!("{error:#}")),
        };
        send(Reply {
            token: request.token,
            result,
        })?;
        if let Ok(job) = dispatch
            && job.result.is_some()
            && job.replay == Replay::AwaitingDelivery
        {
            job.replay = Replay::Delivered;
        }
        Ok(())
    }

    pub(crate) fn handle(&mut self, token: &str, request: ClientRequest) -> Result<ClientReply> {
        self.dispatch(0, token, request, Replay::Evictable)?.reply()
    }

    fn dispatch(
        &mut self,
        owner: u64,
        token: &str,
        request: ClientRequest,
        replay: Replay,
    ) -> Result<&mut Job> {
        anyhow::ensure!(
            !token.is_empty() && token.len() <= 256,
            "invalid update request token"
        );
        let key = match request {
            ClientRequest::Poll { token } => (owner, token),
            ClientRequest::Participant(request) => {
                let key = (owner, token.to_owned());
                if let Some(job) = self.jobs.get(&key) {
                    anyhow::ensure!(
                        job.request == request,
                        "update token reused with a different request"
                    );
                } else {
                    return self.start(key, request, replay);
                }
                key
            },
            ClientRequest::Restart { .. } | ClientRequest::Ready { .. } => {
                bail!("restart readiness must pass through the client render loop")
            },
        };
        let job = self
            .jobs
            .get_mut(&key)
            .context("unknown update request token")?;
        job.collect(&mut self.published);
        Ok(job)
    }

    fn start(
        &mut self,
        key: JobKey,
        request: ParticipantRequest,
        replay: Replay,
    ) -> Result<&mut Job> {
        // ANSI admission historically prunes before it collects a finished worker.
        // Keep that worker's token replayable across this admission.
        if replay == Replay::Evictable && self.jobs.len() >= MAX_REQUESTS {
            self.jobs
                .retain(|_, job| job.replay != Replay::Evictable || job.result.is_none());
            anyhow::ensure!(
                self.jobs.len() < MAX_REQUESTS,
                "too many client update requests; reconnect before retrying"
            );
        }
        self.settle_previous()?;
        let at_capacity = self.jobs.len() >= MAX_REQUESTS;
        if at_capacity {
            anyhow::ensure!(
                self.jobs
                    .iter()
                    .any(|((owner, _), job)| job.replay == Replay::Evictable
                        || (*owner == key.0 && job.replay == Replay::Delivered)),
                "too many client update requests; reconnect before retrying"
            );
        }

        let executable = self
            .executable
            .as_ref()
            .map_err(|error| anyhow!(error.clone()))?
            .clone();
        let invocation = ParticipantInvocation {
            data_dir: self.data_dir.clone(),
            executable: executable.clone(),
            request: request.clone(),
        };
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("client-update".into())
            .spawn(move || {
                let result =
                    participant(&executable, invocation).map_err(|error| format!("{error:#}"));
                let _ = sender.send(result);
            })
            .context("start client update helper")?;

        #[cfg(any(test, feature = "attachment-test-support"))]
        TEST_COUNTS.update(|(instances, jobs)| (instances, jobs + 1));

        // A refusal (including a failed spawn) must preserve the owner's replay rights.
        self.jobs.retain(|(owner, _), job| {
            if *owner == key.0 && job.replay == Replay::Delivered {
                job.replay = Replay::Evictable;
            }
            !(at_capacity && job.replay == Replay::Evictable)
        });
        Ok(self.jobs.entry(key).or_insert(Job {
            request,
            result: None,
            replay,
            receiver,
        }))
    }

    pub(crate) fn validate_restart(
        &self,
        operation: &str,
        executable: &Path,
        target: &SessionConnection,
    ) -> Result<()> {
        anyhow::ensure!(
            self.jobs.values().all(|job| job.result.is_some()),
            "client still has an unacknowledged update operation"
        );
        anyhow::ensure!(
            self.published.as_deref() == Some(operation),
            "client installation has not acknowledged publication for this update"
        );
        let expected = self
            .executable
            .as_ref()
            .map_err(|error| anyhow!(error.clone()))?;
        anyhow::ensure!(
            executable == expected,
            "restart executable differs from this client's prepared installation"
        );
        anyhow::ensure!(
            target
                .name
                .as_ref()
                .is_some_and(|name| !name.as_str().is_empty()),
            "restart target must name the migrated session"
        );
        anyhow::ensure!(
            target.layout.is_none() && target.cwd.is_none(),
            "an update cannot create a new session or change its layout"
        );
        let metadata =
            std::fs::metadata(executable).context("inspect replacement client executable")?;
        anyhow::ensure!(
            metadata.is_file() && metadata.mode() & 0o111 != 0,
            "replacement client is not executable"
        );
        Ok(())
    }
}

fn write_participant_input(output: impl Write, invocation: &ParticipantInvocation) -> Result<()> {
    // SourceChunk's JSON byte array produces a write for each number and separator.
    // Batch those writes before reaching the temporary file; a source update can
    // carry thousands of chunks through this path. Flush before measuring/rewinding
    // the file, and propagate errors rather than relying on BufWriter's Drop.
    let mut output = std::io::BufWriter::new(output);
    serde_json::to_writer(&mut output, invocation).context("encode participant input")?;
    output.flush().context("flush participant input")
}

fn participant(executable: &Path, invocation: ParticipantInvocation) -> Result<serde_json::Value> {
    let mut input = tempfile::tempfile().context("create participant input")?;
    write_participant_input(&mut input, &invocation)?;
    anyhow::ensure!(
        input.metadata().context("inspect participant input")?.len() <= MAX_HELPER_BYTES,
        "oversized participant input"
    );
    input
        .seek(SeekFrom::Start(0))
        .context("rewind participant input")?;
    let output = tempfile::tempfile().context("create participant output")?;
    let errors = tempfile::tempfile().context("create participant diagnostics")?;
    let inventory = matches!(invocation.request, ParticipantRequest::Inventory);
    let mut child = Command::new(executable)
        .arg(PARTICIPANT_ARG)
        .process_group(0)
        .stdin(Stdio::from(input))
        .stdout(Stdio::from(
            output.try_clone().context("duplicate participant output")?,
        ))
        .stderr(Stdio::from(
            errors
                .try_clone()
                .context("duplicate participant diagnostics")?,
        ))
        .spawn()
        .context("launch participant helper")?;
    let deadline = Instant::now() + Duration::from_secs(15 * 60);
    let result = (|| loop {
        let too_large = [&output, &errors].into_iter().any(|file| {
            file.metadata()
                .map_or(true, |meta| meta.len() > MAX_HELPER_BYTES)
        });
        anyhow::ensure!(
            !too_large,
            "participant response exceeded its limit; inspect the operation journal"
        );
        if let Some(status) = child.try_wait().context("wait for participant helper")? {
            let stdout = read_bounded(output, MAX_HELPER_BYTES)?;
            if !status.success() {
                bail!(
                    "participant helper failed: {}",
                    String::from_utf8_lossy(&read_bounded(errors, MAX_HELPER_BYTES)?).trim()
                );
            }
            let mut result = serde_json::from_slice::<Result<serde_json::Value, String>>(&stdout)
                .context("decode participant reply")?
                .map_err(anyhow::Error::msg)?;
            if inventory {
                stamp_running_version(&mut result)?;
            }
            return Ok(result);
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "participant helper timed out; inspect the operation journal before retrying"
        );
        std::thread::park_timeout(Duration::from_millis(20));
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

fn stamp_running_version(inventory: &mut serde_json::Value) -> Result<()> {
    let inventory = inventory
        .as_object_mut()
        .context("participant inventory is not an object")?;
    inventory.insert(
        "running_version".into(),
        serde_json::Value::String(yinz_runtime::consts::VERSION.into()),
    );
    let capabilities = inventory
        .get_mut("capabilities")
        .and_then(serde_json::Value::as_object_mut)
        .context("participant inventory is missing capabilities")?;
    capabilities.insert(
        "source_binary_sha256".into(),
        serde_json::to_value(yinz_runtime::session_update::running_executable_digest().ok())
            .context("encode running client executable identity")?,
    );
    Ok(())
}

fn read_bounded(mut file: File, maximum: u64) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))
        .context("rewind update file")?;
    let mut bytes = Vec::new();
    file.take(maximum + 1)
        .read_to_end(&mut bytes)
        .context("read update file")?;
    anyhow::ensure!(
        bytes.len() as u64 <= maximum,
        "update file exceeded its limit"
    );
    Ok(bytes)
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Resume {
    pub operation: String,
    pub source_client: yinz_types::data::ClientId,
    pub cli_args: yinz_cli::args::CliArgs,
    #[serde(serialize_with = "config_kdl")]
    pub config: yinz_config::config::Config,
    pub options: yinz_types::input::options::Options,
    pub remote_host: Option<String>,
    pub target: SessionConnection,
}

fn config_kdl<S: serde::Serializer>(
    config: &yinz_config::config::Config,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let text = config.to_string(false).map_err(serde::ser::Error::custom)?;
    serializer.serialize_str(&text)
}

/// A [`Resume`] as written, its configuration still KDL text: layouts its actions name resolve
/// against the session's layout dir, which only the resumed process can find.
#[derive(Deserialize)]
struct ResumeFile {
    operation: String,
    source_client: yinz_types::data::ClientId,
    cli_args: yinz_cli::args::CliArgs,
    config: String,
    options: yinz_types::input::options::Options,
    remote_host: Option<String>,
    target: SessionConnection,
}

impl Resume {
    pub(crate) fn decode(bytes: &[u8], search: &yinz_runtime::ConfigSearch) -> Result<Self> {
        let file: ResumeFile =
            serde_json::from_slice(bytes).context("decode client resume state")?;
        let layout_dir =
            yinz_config::config::session_layout_dir(file.cli_args.config_dir.as_deref(), search);
        let config =
            yinz_config::config::Config::from_kdl_in(&file.config, None, layout_dir.as_deref())
                .map_err(|error| anyhow!("{error}"))
                .context("decode resumed client configuration")?;
        Ok(Self {
            operation: file.operation,
            source_client: file.source_client,
            cli_args: file.cli_args,
            config,
            options: file.options,
            remote_host: file.remote_host,
            target: file.target,
        })
    }
}

pub(crate) struct Restart {
    pub executable: PathBuf,
    pub resume: Resume,
}

impl Restart {
    /// Called only after all terminal modes have been restored. A failed exec leaves the old
    /// client alive, and the caller reconnects it instead of claiming replacement succeeded.
    pub fn exec(&self) -> Result<()> {
        let mut file = tempfile::Builder::new()
            .prefix(".yinz-client-resume-")
            .tempfile()
            .context("create private client resume file")?;
        serde_json::to_writer(&mut file, &self.resume).context("write client resume state")?;
        file.flush().context("flush client resume state")?;
        file.as_file()
            .sync_all()
            .context("sync client resume state")?;
        anyhow::ensure!(
            file.as_file()
                .metadata()
                .context("inspect client resume state")?
                .len()
                <= MAX_RESUME_BYTES,
            "client resume state exceeded its limit"
        );
        let error = Command::new(&self.executable)
            .arg(RESUME_ARG)
            .arg(file.path())
            .exec();
        // The temporary file remains owned here on failure and is removed by Drop.
        Err(error).context("replace attached client executable")
    }
}

/// Entry point for the hidden resume command. Only private, regular, same-user files are read.
pub fn resume_client(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    path: &Path,
) -> Result<i32> {
    use std::os::unix::fs::OpenOptionsExt;
    anyhow::ensure!(
        path.file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(".yinz-client-resume-")),
        "invalid client resume file name"
    );
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW)
        .open(path)
        .context("open client resume state")?;
    let metadata = file.metadata().context("inspect client resume state")?;
    anyhow::ensure!(
        metadata.is_file()
            && metadata.uid() == nix::unistd::geteuid().as_raw()
            && metadata.mode() & 0o077 == 0,
        "client resume state must be a private file owned by this user"
    );
    let resume = Resume::decode(&read_bounded(file, MAX_RESUME_BYTES)?, paths.config())?;
    std::fs::remove_file(path).context("remove consumed client resume state")?;
    run_resume(paths, resume, true)
}

pub(crate) fn run_resume(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    resume: Resume,
    replaced: bool,
) -> Result<i32> {
    let os =
        crate::os_input_output::get_client_os_input().context("open resumed client terminal")?;
    run_resume_with_os(paths, resume, replaced, Box::new(os))
}

pub(crate) fn run_resume_with_os(
    paths: std::sync::Arc<yinz_runtime::RuntimePaths>,
    mut resume: Resume,
    replaced: bool,
    os: Box<dyn crate::os_input_output::ClientOsApi>,
) -> Result<i32> {
    resume.cli_args.update_resume = replaced.then(|| resume.operation.clone());
    // Keep the local resume marker on exec failure too, so startup uses the
    // captured configuration. Without update_resume it advertises no readiness.
    resume.cli_args.update_source_client = Some(resume.source_client.get());
    let name = resume
        .target
        .name
        .clone()
        .context("client resume requires a session name")?;
    crate::remote_sessions::validate_name(name.as_str())?;
    let (mut info, mut cancellation) = if let Some(host) = &resume.remote_host {
        let cancellation = crate::remote_sessions::StartupCancellation::new()?;
        // Updating must only reattach: an absent endpoint must never resurrect commands.
        let forward = crate::remote_sessions::connect(
            paths.socket_dir(),
            host,
            name.as_str(),
            false,
            &cancellation.cancelled,
            &resume.config.env,
        )?;
        let socket = forward.socket().to_owned();
        crate::remote_sessions::set_forward(Some(forward));
        (
            crate::ClientInfo::Remote {
                host: host.clone(),
                name,
                socket,
                cancelled: cancellation.cancelled.clone(),
            },
            Some(cancellation),
        )
    } else {
        anyhow::ensure!(
            matches!(
                yinz_session::sessions::session_status(&paths, &name)
                    .map_err(std::io::Error::from)
                    .context("probe migrated session")?,
                yinz_ipc::probe::SessionProbe::Alive
            ),
            "migrated session is not available; refusing to restart its commands"
        );
        (
            crate::ClientInfo::Attach(name, resume.options.clone()),
            None,
        )
    };
    loop {
        let outcome = crate::start_client(
            paths.clone(),
            os.clone(),
            resume.cli_args.clone(),
            resume.config.clone(),
            resume.options.clone(),
            info,
            resume.target.tab_position,
            resume.target.pane_id,
            false,
            false,
            cancellation.take(),
        );
        if outcome.exit_status != 0 {
            return Ok(outcome.exit_status);
        }
        let Some(target) = outcome.reconnect_to_session else {
            return Ok(0);
        };
        // Subsequent user-requested session switches retain their ordinary create behavior.
        let next = crate::session_switch::legacy_reconnect(
            &paths,
            target.clone(),
            resume.remote_host.clone(),
            &resume.options,
            &*os,
            &resume.config.env,
        )
        .map_err(|outcome| anyhow!(outcome.exit_msg))?;
        (info, cancellation) = next;
        resume.target = target;
        resume.cli_args.update_resume = None;
        resume.cli_args.update_source_client = None;
    }
}

#[cfg(test)]
#[path = "unit/update.rs"]
mod tests;
