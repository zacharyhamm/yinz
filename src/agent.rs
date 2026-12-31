//! Direct agent control requests. The server owns target checks, submission and observation.
use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use yinz_cli::args::{Agent, CliArgs};
use yinz_ipc::ipc::{
    ClientToServerMsg, IpcReceiverWithContext, IpcRecv, IpcSenderWithContext, ServerToClientMsg,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::control::{
    AgentOutcome, AgentRequest, AgentResponse, MAX_PROMPT_BYTES, MAX_TIMEOUT_MS,
};
use yinz_types::agent::AgentSpawnSpec;

pub(crate) fn run(
    paths: &yinz_runtime::RuntimePaths,
    mut command: Agent,
    opts: &CliArgs,
) -> Result<i32> {
    match &command {
        Agent::Claude { command, args } => {
            return launch_with_theme(paths, "claude", command, args)
        },
        Agent::CodexUntracked { command, args } => {
            return launch_with_theme(paths, "codex", command, args)
        },
        Agent::Codex { command, args } => {
            return yinz_codex::launch(command, args, &paths.agent_environment())
        },
        Agent::Muse { command, args } => {
            return yinz_muse::launch(command, args, &paths.agent_environment())
        },
        Agent::CodexReport => {
            yinz_codex::report(
                &std::env::current_exe().context("find this yinz binary")?,
                &paths.agent_environment(),
            )?;
            return Ok(0);
        },
        Agent::MuseReport => {
            yinz_muse::report(
                &std::env::current_exe().context("find this yinz binary")?,
                &paths.agent_environment(),
            )?;
            return Ok(0);
        },
        Agent::Question { kind, conversation } => {
            use yinz_process::questions::{ask_from_hook, HookOutcome, HookRoute};
            let outcome = ask_from_hook(
                paths.socket_dir(),
                HookRoute::from_env(),
                kind,
                conversation,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            )?;
            return Ok(i32::from(!matches!(outcome, HookOutcome::Answered { .. })));
        },
        Agent::Permission { kind, conversation } => {
            use yinz_process::questions::{request_permission_from_hook, HookOutcome, HookRoute};
            let outcome = request_permission_from_hook(
                paths.socket_dir(),
                HookRoute::from_env(),
                kind,
                conversation,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            )?;
            return Ok(i32::from(outcome != HookOutcome::Allowed));
        },
        _ => {},
    }
    if let Agent::Watch { filters, json } = command {
        crate::commands::stream_session_events(
            paths,
            yinz_cli::args::EventsCli {
                event_type: vec!["agent_lifecycle".into()],
                filters,
                text: !json,
            },
            opts.session.clone(),
            None,
        );
        return Ok(0);
    }
    let json = command.json();
    let submission_id = submission_id(&mut command);
    match run_inner(paths, command, opts) {
        Ok(code) => Ok(code),
        Err(error) if json => {
            let (outcome, error) = match error.downcast::<RequestFailed>() {
                Ok(RequestFailed(error)) => (AgentOutcome::Failed, error),
                Err(error) => (AgentOutcome::Rejected, error),
            };
            let mut response = AgentResponse::new(outcome);
            if outcome == AgentOutcome::Failed {
                response.submission_id = submission_id;
            }
            response.message = Some(format!("{error:#}"));
            print_response(&response, true, &mut std::io::stdout().lock())?;
            Ok(1)
        },
        Err(error) => Err(match error.downcast::<RequestFailed>() {
            Ok(RequestFailed(error)) => match submission_id {
                Some(id) => error.context(format!(
                    "submission {id}; outcome may be unknown, inspect the pane and retrieve this submission before retrying"
                )),
                None => error,
            },
            Err(error) => error,
        }),
    }
}

/// Report a session selection failure before any request leaves. JSON commands
/// receive a rejection. Event streams keep diagnostics on stderr.
pub(crate) fn report_rejection(opts: &CliArgs, error: &anyhow::Error) -> bool {
    let Some(yinz_cli::args::Command::Agent(command)) = &opts.command else {
        return false;
    };
    if matches!(command, Agent::Watch { .. }) || !command.json() {
        return false;
    }
    let mut response = AgentResponse::new(AgentOutcome::Rejected);
    response.message = Some(format!("{error:#}"));
    print_response(&response, true, &mut std::io::stdout().lock()).is_ok()
}

/// Establish an identity before any IPC so a lost response does not lose the submission.
fn submission_id(command: &mut Agent) -> Option<String> {
    match command {
        Agent::Prompt { submission, .. } => Some(
            submission
                .get_or_insert_with(|| uuid::Uuid::new_v4().to_string())
                .clone(),
        ),
        Agent::Wait { submission, .. } => submission.clone(),
        _ => None,
    }
}

/// An error after the request left for the session, as opposed to one found before sending.
/// With `--json`, the first is `failed` and the second `rejected`.
#[derive(Debug)]
struct RequestFailed(anyhow::Error);

impl std::fmt::Display for RequestFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for RequestFailed {}

fn run_inner(
    paths: &yinz_runtime::RuntimePaths,
    mut command: Agent,
    opts: &CliArgs,
) -> Result<i32> {
    let (explicit, caller) = if let Agent::NotifyIfYielded { pane_ref, .. }
    | Agent::CaptureController {
        target: None,
        pane_ref,
        ..
    } = &command
    {
        if crate::remote_commands::selected().is_some() || opts.session.is_some() {
            bail!("this command selects the owning session through --pane-ref");
        }
        let (session, pane) =
            yinz_process::pane_context::resolve_pane_ref(pane_ref, paths.socket_dir())
                .context("resolve controller pane reference")?;
        if let Agent::CaptureController { target, .. } = &mut command {
            *target = Some(yinz_types::pane_id::PaneId::Terminal(pane));
        }
        (Some(session), Some(pane))
    } else {
        crate::remote_commands::pane_target(paths, opts.session.clone().map(Into::into))?
    };
    let explicit = explicit.map(|session| session.into_string());
    let session = match explicit {
        Some(session) => session,
        None => crate::commands::resolve_session(yinz_cli::sessions::get_active_session(paths))
            .map_err(|error| {
                if yinz_cli::sessions::sessions_denied(paths) {
                    anyhow!(yinz_cli::sessions::no_active_session_message(paths))
                } else {
                    error
                }
            })?,
    };
    yinz_session::sessions::validate_session_name(&session).map_err(|error| anyhow!(error))?;
    if let Agent::Archive(yinz_cli::agent_archive::AgentArchive::AgentHistoryRepair {
        run_id,
        apply,
        ..
    }) = &command
    {
        let send = |op: &str, args: serde_json::Value| -> Result<serde_json::Value> {
            let reply = yinz_client::store_client::request(
                &crate::remote_commands::target(paths, &session.clone().into())?,
                yinz_cli::projects::pipe_action(
                    "agent_action",
                    serde_json::json!({"op":op,"args":args,"structured_reply":true}),
                ),
                caller,
            )
            .context("request history repair from owning agent service")?;
            Ok(reply)
        };
        let snapshot = send(
            "agent_history_repair_snapshot",
            serde_json::json!({"run_id":run_id}),
        )?;
        let run = &snapshot["run"];
        if run["kind"] != "claude" || !run["host"].is_null() || !run["bubblewrap"].is_null() {
            bail!("history repair requires a local Claude transcript in this environment");
        }
        let provider_session = run["session_id"]
            .as_str()
            .context("recorded provider session missing")?;
        // Claude keeps the transcript under the folder that the conversation started in.
        let cwd = [&run["start_cwd"], &run["cwd"]]
            .into_iter()
            .filter_map(serde_json::Value::as_str)
            .find(|cwd| !cwd.trim().is_empty())
            .context("recorded working directory missing")?;
        let path = yinz_agent_runtime::history::transcript(cwd, provider_session)
            .context("local Claude transcript unavailable")?;
        let recovered = yinz_agent_runtime::history::recover(&path, provider_session, None);
        let reply = send(
            "agent_history_repair",
            serde_json::json!({"run_id":run_id,"apply":apply,
            "expected_rev":snapshot["expected_rev"],"expected_revision":run["revision"],"messages":recovered.messages}),
        )?;
        allow_closed_stdout(writeln!(std::io::stdout().lock(),"{}",serde_json::json!({"repair":reply,"files":recovered.files,"diagnostics":recovered.diagnostics})).context("write history repair report"))?;
        return Ok(0);
    }
    let action = match &command {
        Agent::Archive(archive) => Some(archive.action().map_err(anyhow::Error::msg)?),
        Agent::Register { pane_id, kind, .. } => Some(yinz_cli::projects::pipe_action(
            "agent_action",
            serde_json::json!({"op":"agent_register","args":{"pane_id":pane_id,"kind":kind},"structured_reply":true}),
        )),
        _ => None,
    };
    if let Some(action) = action {
        let reply = yinz_client::store_client::request(
            &crate::remote_commands::target(paths, &session.into())?,
            action,
            caller,
        )
        .map_err(|error| anyhow!(RequestFailed(error)))?;
        allow_closed_stdout(
            writeln!(std::io::stdout().lock(), "{reply}").context("cannot write agent reply"),
        )?;
        return Ok(0);
    }
    let (request, json, timeout) = request(command, &mut std::io::stdin())?;
    let response = exchange(paths, &session, request, timeout)
        .map_err(|error| anyhow!(RequestFailed(error)))?;
    print_response(&response, json, &mut std::io::stdout().lock())?;
    Ok(
        if matches!(
            response.outcome,
            AgentOutcome::Ok | AgentOutcome::Submitted | AgentOutcome::Completed
        ) {
            0
        } else {
            1
        },
    )
}

fn request(mut command: Agent, stdin: &mut impl Read) -> Result<(AgentRequest, bool, Duration)> {
    submission_id(&mut command);
    let mut timeout = Duration::from_secs(30);
    let (request, json) = match command {
        Agent::List { project, json } => (AgentRequest::List { project }, json),
        Agent::Claude { .. }
        | Agent::CodexUntracked { .. }
        | Agent::Codex { .. }
        | Agent::CodexReport
        | Agent::Muse { .. }
        | Agent::MuseReport
        | Agent::Watch { .. }
        | Agent::Question { .. }
        | Agent::Permission { .. }
        | Agent::Archive(_)
        | Agent::Register { .. } => {
            bail!("archive and registration use background services")
        },
        Agent::CaptureController {
            pane_ref,
            target,
            json,
        } => (
            AgentRequest::CaptureController {
                pane_ref: pane_ref.into(),
                pane_id: target.context("controller pane was not resolved")?,
            },
            json,
        ),
        Agent::NotifyIfYielded {
            pane_ref,
            fence,
            question_token,
            input_revision,
            expires_at_unix_ms,
            message,
            json,
        } => {
            use yinz_types::agent::control::ControllerYield;
            let expected = match (question_token, input_revision) {
                (Some(token), None) if !token.is_empty() => ControllerYield::Question { token },
                (None, Some(input_revision)) => ControllerYield::Completion { input_revision },
                _ => bail!("supply a question token or a completion input revision"),
            };
            timeout = Duration::from_secs(5);
            let expires_at_unix_ms = match expires_at_unix_ms {
                Some(ms) => yinz_types::units::UnixMillis::new(ms),
                None => {
                    let now = std::time::UNIX_EPOCH
                        .elapsed()
                        .context("read notification clock")?;
                    (now + timeout)
                        .as_millis()
                        .try_into()
                        .context("compute notification expiry")?
                },
            };
            (
                AgentRequest::NotifyIfYielded {
                    pane_ref: pane_ref.into(),
                    target: serde_json::from_str(&fence)
                        .context("parse controller identity fence")?,
                    expected,
                    expires_at_unix_ms,
                    message,
                },
                json,
            )
        },
        Agent::CloseoutSupport { json } => (AgentRequest::CloseoutSupport, json),
        Agent::CloseoutSnapshot { target, json } => {
            (AgentRequest::CloseoutSnapshot { pane_id: target }, json)
        },
        Agent::CloseoutClose { fence, json } => (
            AgentRequest::CloseoutClose {
                fence: serde_json::from_str(&fence).context("parse controller closeout fence")?,
            },
            json,
        ),
        Agent::CloseCompleted {
            target,
            conversation,
            submission,
            json,
        } => (
            AgentRequest::CloseCompleted {
                submission_id: submission,
                pane_id: target,
                expected_session_id: Some(conversation),
            },
            json,
        ),
        Agent::Status {
            target,
            conversation,
            json,
        } => (
            AgentRequest::Status {
                pane_id: target,
                expected_session_id: conversation,
            },
            json,
        ),
        Agent::Show {
            target,
            conversation,
            json,
        } => (
            AgentRequest::Show {
                pane_id: target,
                expected_session_id: conversation,
            },
            json,
        ),
        Agent::Hide {
            target,
            conversation,
            json,
        } => (
            AgentRequest::Hide {
                pane_id: target,
                expected_session_id: conversation,
            },
            json,
        ),
        Agent::LaunchSupport { json } => (AgentRequest::LaunchSupport, json),
        Agent::LaunchStatus { launch_id, json } => (AgentRequest::LaunchStatus { launch_id }, json),
        Agent::Spawn {
            launch_id,
            stack_for,
            stack_for_ref,
            tab_for_ref,
            tab,
            new_tab,
            suppressed,
            kind,
            file,
            project,
            new_project,
            destination,
            remote_host,

            worktree,
            cwd,
            branch,
            base,
            worktree_dir,
            model,
            effort,
            permission_mode,
            resume,
            reuse,
            allow_outside_worktree,
            bubblewrap,
            allow_yinz,
            metadata,
            json,
        } => {
            let metadata = parse_pane_metadata(&metadata).context("parse spawn metadata")?;
            let mut input = if let Some(file) = file {
                let mut source = String::new();
                if file == Path::new("-") {
                    stdin
                        .read_to_string(&mut source)
                        .context("read spawn configuration")?;
                } else {
                    source = std::fs::read_to_string(file).context("read spawn configuration")?;
                }
                serde_json::from_str::<serde_json::Value>(&source)
                    .context("parse spawn configuration")?
            } else {
                serde_json::json!({})
            };
            let fields = input
                .as_object_mut()
                .context("spawn configuration must be an object")?;
            if fields.contains_key("prompt") || fields.contains_key("reuse_prompt") {
                bail!("spawn does not accept prompt or reuse_prompt; spawn, wait, then prompt");
            }
            let overrides = serde_json::json!({"launch_id":launch_id,"kind":kind,"project":project,"new_project":new_project,"destination":destination,"remote_host":remote_host,
                "worktree":worktree,
                "cwd":cwd,"branch":branch,"base":base,"worktree_dir":worktree_dir,"model":model,
                "effort":effort,"permission_mode":permission_mode,"resume":resume});
            fields.extend(
                overrides
                    .as_object()
                    .context("spawn overrides")?
                    .iter()
                    .filter(|(_, value)| !value.is_null())
                    .map(|(key, value)| (key.clone(), value.clone())),
            );
            if bubblewrap {
                fields.insert("bubblewrap".into(), true.into());
            }
            if reuse {
                fields.insert("reuse".into(), true.into());
            }
            if allow_outside_worktree {
                fields.insert("allow_outside_worktree".into(), true.into());
            }
            if tab.is_some() || new_tab.is_some() || suppressed {
                fields.remove("tab");
                fields.remove("new_tab");
                fields.remove("suppressed");
                if let Some(tab) = tab {
                    fields.insert("tab".into(), tab.into());
                }
                if let Some(name) = new_tab {
                    fields.insert("new_tab".into(), name.map_or(true.into(), Into::into));
                }
                if suppressed {
                    fields.insert("suppressed".into(), true.into());
                }
            }
            let mut spec_fields = fields.clone();
            for field in [
                "launch_id",
                "tab",
                "new_tab",
                "suppressed",
                "project",
                "remote_host",
                "cwd",
                "new_project",
                "destination",
            ] {
                spec_fields.remove(field);
            }
            let placement = yinz_types::agent::control::AgentPlacement::from_launch_fields(
                &input["tab"],
                &input["new_tab"],
                &input["suppressed"],
            )
            .map_err(|error| anyhow!(error))?;
            if (stack_for.is_some() || stack_for_ref.is_some() || tab_for_ref.is_some())
                && placement != yinz_types::agent::control::AgentPlacement::Automatic
            {
                bail!("stack-for conflicts with launch-file placement");
            }
            let placement = stack_for.map_or(
                placement,
                yinz_types::agent::control::AgentPlacement::ControllerStack,
            );
            let stack = stack_for_ref.is_some();
            let placement = stack_for_ref
                .or(tab_for_ref)
                .map_or(placement, |reference| {
                    yinz_types::agent::control::AgentPlacement::ControllerRef {
                        reference: reference.into(),
                        stack,
                    }
                });
            let mut spec: AgentSpawnSpec =
                serde_json::from_value(spec_fields.into()).context("parse launch options")?;
            if allow_yinz {
                allow_sandboxed_yinz(&mut spec)?;
            }
            let project: Option<String> =
                serde_json::from_value(input["project"].clone()).context("parse project")?;
            let remote_host: Option<String> =
                serde_json::from_value(input["remote_host"].clone()).context("parse SSH host")?;
            let mut cwd: Option<std::path::PathBuf> =
                serde_json::from_value(input["cwd"].clone()).context("parse cwd")?;
            let name: Option<String> = serde_json::from_value(input["new_project"].clone())
                .context("parse new project name")?;
            let destination: Option<std::path::PathBuf> =
                serde_json::from_value(input["destination"].clone())
                    .context("parse new project destination")?;
            let launch_id: Option<String> =
                serde_json::from_value(input["launch_id"].clone()).context("parse launch ID")?;
            if let Some(id) = &launch_id {
                yinz_types::agent::control::validate_submission_id(id).map_err(|e| anyhow!(e))?;
            }
            timeout = Duration::from_secs(120);
            if name.is_some() || destination.is_some() {
                let (Some(name), Some(destination)) = (name, destination) else {
                    bail!("new_project and destination are required together (--new-project NAME --destination PATH)");
                };
                for field in [
                    "project",
                    "cwd",
                    "remote_host",
                    "branch",
                    "base",
                    "worktree",
                    "worktree_dir",
                    "reuse",
                    "resume",
                ] {
                    if input.get(field).is_some_and(|value| !value.is_null()) {
                        bail!("new_project cannot be combined with {field}");
                    }
                }
                return Ok((
                    AgentRequest::Launch {
                        launch_id: launch_id.unwrap_or_default(),
                        request: yinz_types::agent::launch::LaunchRequest {
                            new_project: Some((
                                name,
                                if crate::remote_commands::selected().is_some() {
                                    destination
                                } else {
                                    std::path::absolute(destination)
                                        .context("resolve destination")?
                                },
                            )),
                            spec,
                            placement,
                            cwd: None,
                            project: None,
                            remote_host: None,
                            metadata,
                        },
                    },
                    json,
                    timeout,
                ));
            }
            if crate::remote_commands::selected().is_some() {
                check_remote_spawn_directory(
                    cwd.as_deref(),
                    project.is_some(),
                    remote_host.is_some(),
                )?;
            } else if remote_host.is_none() {
                if let Some(path) = cwd {
                    cwd = Some(std::path::absolute(path).context("resolve cwd")?);
                } else if project.is_none() {
                    cwd = Some(std::env::current_dir().context("read cwd")?);
                }
            }
            (
                AgentRequest::Launch {
                    launch_id: launch_id.unwrap_or_default(),
                    request: yinz_types::agent::launch::LaunchRequest {
                        placement,
                        spec,
                        cwd,
                        project,
                        remote_host,
                        new_project: None,
                        metadata,
                    },
                },
                json,
            )
        },
        Agent::Restart {
            target,
            session,
            text,
            file,
            json,
        } => {
            let prompt = if text.is_some() || file.is_some() {
                Some(read_prompt(text, file.as_deref(), stdin)?)
            } else {
                None
            };
            (
                AgentRequest::Restart {
                    pane_id: target,
                    session,
                    prompt,
                },
                json,
            )
        },
        Agent::Prompt {
            target,
            text,
            file,
            conversation,
            submission,
            preserve_draft: _,
            wait,
            timeout: requested,
            json,
        } => {
            timeout = requested.unwrap_or(Duration::from_secs(if wait { 600 } else { 30 }));
            let prompt = read_prompt(text, file.as_deref(), stdin)?;
            if let Some(id) = &submission {
                yinz_types::agent::control::validate_submission_id(id)
                    .map_err(anyhow::Error::msg)?;
            }
            (
                AgentRequest::Prompt {
                    pane_id: target,
                    prompt,
                    wait,
                    timeout_ms: timeout_millis(timeout)?,
                    expected_session_id: conversation,
                    submission_id: submission,
                    preserve_draft: false,
                    accept_steered: false,
                },
                json,
            )
        },
        Agent::Wait {
            target,
            conversation,
            submission,
            until,
            timeout: requested,
            json,
        } => {
            timeout = requested;
            let timeout_ms = timeout_millis(timeout)?;
            let request = if let Some(submission_id) = submission {
                yinz_types::agent::control::validate_submission_id(&submission_id)
                    .map_err(anyhow::Error::msg)?;
                AgentRequest::WaitTurn {
                    pane_id: target,
                    expected_session_id: conversation,
                    submission_id,
                    timeout_ms,
                }
            } else {
                AgentRequest::Wait {
                    pane_id: target,
                    until,
                    timeout_ms,
                    expected_session_id: conversation,
                }
            };
            (request, json)
        },
        Agent::Read {
            target,
            conversation,
            lines,
            json,
        } => (
            AgentRequest::Read {
                pane_id: target,
                lines: lines as usize,
                expected_session_id: conversation,
            },
            json,
        ),
        Agent::ClearDraft {
            target,
            conversation,
            input_revision,
            confirm_discard,
            interrupted,
            timeout: requested,
            json,
        } => {
            timeout = requested;
            (
                AgentRequest::ClearDraft {
                    pane_id: target,
                    expected_session_id: conversation,
                    input_revision,
                    confirm_discard,
                    interrupted,
                    timeout_ms: timeout_millis(timeout)?,
                },
                json,
            )
        },
        Agent::Recover {
            target,
            conversation,
            confirm_empty,
            interrupted,
            json,
        } => (
            AgentRequest::Recover {
                pane_id: target,
                expected_session_id: conversation,
                confirm_empty,
                interrupted,
            },
            json,
        ),
        Agent::SendKeys {
            target,
            keys,
            conversation,
            json,
        } => (
            AgentRequest::SendKeys {
                pane_id: target,
                keys: keys
                    .iter()
                    .map(|key| {
                        key.parse()
                            .map_err(|error| anyhow!("invalid key {key:?}: {error}"))
                    })
                    .collect::<Result<_>>()?,
                expected_session_id: conversation,
            },
            json,
        ),
    };
    Ok((request, json, timeout))
}

/// A remote session has no caller directory to resolve against: the server would start the agent
/// in `/` without one, and resolve a relative one against its own working directory. A pane on
/// `--remote-host` keeps its directory as given, for that machine to resolve.
fn check_remote_spawn_directory(
    cwd: Option<&Path>,
    project: bool,
    remote_host: bool,
) -> Result<()> {
    match cwd {
        Some(cwd) if cwd.is_relative() && !remote_host => {
            bail!("agent spawn on a remote session requires an absolute --cwd")
        },
        None if !project && !remote_host => {
            bail!("agent spawn on a remote session requires --cwd or --project")
        },
        _ => Ok(()),
    }
}

/// Parse repeated `--metadata KEY=JSON` values. The key ends at the first `=`; qualified keys
/// such as `yinz.lifecycle.worker` contain dots but no `=`.
fn parse_pane_metadata(entries: &[String]) -> Result<yinz_types::data::PaneMetadataMap> {
    let mut metadata = yinz_types::data::PaneMetadataMap::new();
    for entry in entries {
        let (key, value) = entry
            .split_once('=')
            .with_context(|| format!("--metadata {entry:?} must be KEY=JSON"))?;
        anyhow::ensure!(!key.is_empty(), "--metadata key must not be empty");
        let value: serde_json::Value = serde_json::from_str(value)
            .with_context(|| format!("--metadata {key} value must be JSON"))?;
        anyhow::ensure!(
            metadata.insert(key.to_owned(), value).is_none(),
            "--metadata {key} given more than once"
        );
    }
    yinz_types::data::pane_metadata_bytes(&metadata)
        .map_err(|e| anyhow!(e))
        .context("--metadata exceeds the pane metadata limits")?;
    Ok(metadata)
}

fn timeout_millis(timeout: Duration) -> Result<u64> {
    let millis = timeout
        .as_millis()
        .try_into()
        .context("agent timeout is too large")?;
    if !(1..=MAX_TIMEOUT_MS).contains(&millis) {
        bail!("agent timeout must be between 1ms and 24h");
    }
    Ok(millis)
}

fn read_prompt(text: Option<String>, file: Option<&Path>, stdin: &mut impl Read) -> Result<String> {
    let prompt = match (text, file) {
        (Some(text), None) => text,
        (None, Some(file)) if file == Path::new("-") => {
            let mut text = String::new();
            stdin
                .read_to_string(&mut text)
                .context("cannot read prompt from standard input")?;
            text
        },
        (None, Some(file)) => std::fs::read_to_string(file)
            .with_context(|| format!("cannot read prompt file {}", file.display()))?,
        (Some(_), Some(_)) => bail!("pass prompt TEXT or --file PATH, not both"),
        (None, None) => {
            bail!("provide prompt TEXT or --file PATH (use --file - for standard input)")
        },
    };
    let prompt = prompt
        .replace("\r\n", "\n")
        .trim_end_matches('\n')
        .to_owned();
    if prompt.trim().is_empty() {
        bail!("prompt must not be empty");
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        bail!("prompt must be at most 1 MiB");
    }
    if prompt
        .chars()
        .any(|character| character.is_control() && !matches!(character, '\n' | '\t'))
    {
        bail!("prompt contains a terminal control character; use send-keys for deliberate terminal input");
    }
    Ok(prompt)
}

/// Codex's Linux sandbox blocks `connect()` on every socket, the session's included, unless
/// the sandbox has network access. Neither writable roots nor a Unix socket allowlist lifts it.
fn allow_sandboxed_yinz(spec: &mut AgentSpawnSpec) -> Result<()> {
    yinz_agent_runtime::launch::allow_sandboxed_yinz(spec).map_err(anyhow::Error::msg)
}

fn exchange(
    paths: &yinz_runtime::RuntimePaths,
    session: &str,
    request: AgentRequest,
    timeout: Duration,
) -> Result<AgentResponse> {
    let socket = match yinz_ipc::consts::ipc_connect(
        &crate::remote_commands::target(paths, &session.into())?.socket,
    ) {
        Ok(socket) => socket,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            bail!(yinz_cli::sessions::denied_session_message(session))
        },
        Err(error) => {
            return Err(error).with_context(|| format!("cannot connect to session {session}"))
        },
    };
    exchange_on_socket(socket, request, timeout)
}

fn exchange_on_socket(
    socket: interprocess::local_socket::Stream,
    request: AgentRequest,
    timeout: Duration,
) -> Result<AgentResponse> {
    let mut sender = IpcSenderWithContext::<ClientToServerMsg>::new(socket);
    let mut receiver = sender
        .get_receiver::<ServerToClientMsg>()
        .context("cannot set up agent reply")?;
    let mut request = request;
    if let AgentRequest::Launch {
        launch_id,
        request: launch,
    } = &mut request
    {
        sender
            .send_client_msg(ClientToServerMsg::AgentControl(AgentRequest::LaunchSupport))
            .context("server must support agent-launch-transaction-v2; launch was not sent")?;
        let support = receive_response(&mut receiver, Instant::now() + Duration::from_secs(5))
            .context("launch capability unavailable; launch was not sent")?;
        anyhow::ensure!(
            support.outcome == AgentOutcome::Ok
                && support.output.as_deref() == Some(yinz_types::agent::launch::CAPABILITY),
            "server does not support agent-launch-transaction-v2; launch was not sent"
        );
        // An older server would accept the request and silently drop the metadata.
        anyhow::ensure!(
            launch.metadata.is_empty()
                || support
                    .launch_features
                    .iter()
                    .any(|feature| feature == yinz_types::agent::launch::PANE_METADATA_FEATURE),
            "server does not support pane-metadata launches; launch was not sent"
        );
        anyhow::ensure!(
            !matches!(
                launch.placement,
                yinz_types::agent::control::AgentPlacement::ControllerRef { .. }
            ) || support
                .launch_features
                .iter()
                .any(|feature| feature == yinz_types::agent::launch::CONTROLLER_REF_FEATURE),
            "server does not support controller-ref placement; launch was not sent"
        );
        if launch_id.is_empty() {
            let server = support
                .server_instance
                .context("launch server identity unavailable")?;
            *launch_id = format!("{server}.{}", uuid::Uuid::new_v4());
        }
    }
    if let AgentRequest::Spawn {
        placement, spec, ..
    }
    | AgentRequest::SpawnNewProject {
        placement, spec, ..
    } = &request
    {
        for (required, probe, feature, token) in [
            (
                matches!(
                    placement,
                    yinz_types::agent::control::AgentPlacement::ControllerStack(_)
                ),
                AgentRequest::SpawnStackSupport,
                "controller stack",
                "agent-controller-stack-v1",
            ),
            (
                matches!(
                    placement,
                    yinz_types::agent::control::AgentPlacement::Tab(_)
                        | yinz_types::agent::control::AgentPlacement::NewTab(_)
                ),
                AgentRequest::SpawnPlacementSupport,
                "tab placement",
                "agent-tab-placement-v1",
            ),
            (
                matches!(
                    placement,
                    yinz_types::agent::control::AgentPlacement::Suppressed(_)
                ),
                AgentRequest::SpawnSuppressedSupport,
                "suppressed agent",
                "agent-suppressed-v1",
            ),
            (
                spec.bubblewrap,
                AgentRequest::SpawnBubblewrapSupport,
                "Bubblewrap",
                "agent-bubblewrap-v1",
            ),
        ] {
            if !required {
                continue;
            }
            let guidance = format!("server did not confirm {feature} support; restart the session with this Yinz version (spawn was not sent)");
            sender
                .send_client_msg(ClientToServerMsg::AgentControl(probe))
                .context(guidance.clone())?;
            let response = receive_response(&mut receiver, Instant::now() + Duration::from_secs(5))
                .context(guidance.clone())?;
            if response.outcome != AgentOutcome::Ok || response.output.as_deref() != Some(token) {
                bail!(guidance);
            }
        }
    }
    // The server's deadline determines the outcome. Allow its timeout result to arrive.
    let deadline = Instant::now()
        .checked_add(timeout)
        .and_then(|deadline| deadline.checked_add(Duration::from_secs(2)))
        .context("agent timeout is too large")?;
    let observation = match &request {
        AgentRequest::Launch { launch_id, request } => Some((
            launch_id.clone(),
            request.digest().context("digest launch request")?,
        )),
        AgentRequest::LaunchStatus { launch_id } => Some((launch_id.clone(), String::new())),
        _ => None,
    };
    let result = sender
        .send_client_msg(ClientToServerMsg::AgentControl(request))
        .context("cannot send agent request")
        .and_then(|()| receive_response(&mut receiver, deadline));
    sender
        .send_client_msg(ClientToServerMsg::ClientExited)
        .context("disconnecting agent client")
        .non_fatal();
    match (result, observation) {
        (Err(error), Some((launch_id, request_digest))) => {
            use yinz_types::agent::launch::*;
            let server_instance = launch_id
                .split_once('.')
                .map_or("unavailable", |(server, _)| server)
                .to_owned();
            let mut response = AgentResponse::new(AgentOutcome::StatusUnavailable);
            response.message = Some(format!("launch observation unavailable: {error:#}; query launch-status {launch_id}; do not spawn again"));
            response.launch = Some(LaunchReceipt {
                version: 2,
                launch_id,
                request_digest,
                server_instance,
                outcome: LaunchOutcome::Unknown,
                phase: LaunchPhase::Starts,
                reason: Some(LaunchReason::TransportUnavailable),
                process: ProcessState::Unknown,
                resources: Default::default(),
                spawned: None,
                disposition: WorkerDisposition::Unknown,
            });
            Ok(response)
        },
        (result, _) => result,
    }
}

// The router can acknowledge a request before the screen thread answers it.
// Ignore those acknowledgements without extending the original deadline.
fn receive_response(
    receiver: &mut IpcReceiverWithContext<ServerToClientMsg>,
    deadline: Instant,
) -> Result<AgentResponse> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("session did not answer the agent request before the deadline; the request was not retried");
        }
        receiver
            .set_recv_timeout(Some(remaining))
            .context("cannot bound agent reply wait")?;
        match receiver.recv_server_msg() {
            IpcRecv::Msg(ServerToClientMsg::AgentControl(response), _) => return Ok(response),
            IpcRecv::Msg(ServerToClientMsg::LogError { lines }, _) => bail!("{}", lines.join("\n")),
            IpcRecv::Msg(ServerToClientMsg::Exit { exit_reason }, _) => bail!("session exited before answering the agent request: {exit_reason:?}"),
            IpcRecv::Eof => bail!("session disconnected before answering the agent request; the request was not retried"),
            IpcRecv::Malformed => bail!("invalid agent reply from session"),
            IpcRecv::Idle => bail!("session did not answer the agent request before the deadline; the request was not retried"),
            _ => {},
        }
    }
}

fn print_response(response: &AgentResponse, json: bool, out: &mut impl Write) -> Result<()> {
    allow_closed_stdout(
        write_response(response, json, out)
            .and_then(|()| out.flush().context("cannot flush agent response")),
    )
}

pub(crate) fn allow_closed_stdout(result: Result<()>) -> Result<()> {
    match result {
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::BrokenPipe) =>
        {
            Ok(())
        },
        result => result,
    }
}

fn write_response(response: &AgentResponse, json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        let mut value = serde_json::to_value(response).context("cannot encode agent response")?;
        if let Some(restarted) = &response.restarted {
            value["restarted"]["pane_id"] = restarted.pane_id.to_string().into();
        }
        if let Some(spawned) = &response.spawned {
            value["spawned"]["pane_id"] = spawned.pane_id.to_string().into();
            if !spawned.occupied_by.is_empty() {
                value["spawned"]["occupied_by"] = spawned
                    .occupied_by
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .into();
            }
        }
        writeln!(out, "{value}").context("cannot write agent response")?;
        return Ok(());
    }
    if let Some(fence) = &response.closeout_target {
        writeln!(
            out,
            "{}",
            serde_json::to_string_pretty(fence).context("encode controller closeout identity")?
        )
        .context("write controller closeout identity")?;
    }
    if let Some(cursor) = &response.watch_cursor {
        writeln!(out, "Watch cursor: {cursor}").context("write controller watch cursor")?;
    }
    if let Some(launch) = &response.launch {
        writeln!(
            out,
            "Launch: {} {:?} ({:?}, {:?}, {:?})",
            launch.launch_id, launch.outcome, launch.phase, launch.process, launch.disposition
        )
        .context("write launch receipt")?;
        if launch.outcome != yinz_types::agent::launch::LaunchOutcome::Started {
            writeln!(
                out,
                "Observe: yinz agent launch-status {} --json",
                launch.launch_id
            )
            .context("write launch observation route")?;
        }
    }
    if let Some(output) = &response.output {
        write!(out, "{output}").context("cannot write agent output")?;
        if !output.is_empty() && !output.ends_with('\n') {
            writeln!(out).context("cannot finish agent output")?;
        }
        if response.outcome == AgentOutcome::Ok {
            return Ok(());
        }
    }
    if let Some(spawned) = &response.spawned {
        writeln!(
            out,
            "{}\t{}\t{}",
            spawned.pane_id,
            spawned.branch.as_deref().unwrap_or("-"),
            spawned
                .cwd
                .as_deref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "-".into())
        )
        .context("cannot write spawned agent")?;
        if let Some(tab) = spawned.tab_id {
            writeln!(
                out,
                "Tab: {tab}{}",
                if spawned.created_tab_id == Some(tab) {
                    " (created)"
                } else {
                    ""
                }
            )
            .context("cannot write spawned tab")?;
        }
    }
    if let Some(restarted) = &response.restarted {
        writeln!(
            out,
            "{}\t{}",
            restarted.pane_id,
            restarted.session_id.as_deref().unwrap_or("-")
        )
        .context("cannot write restarted agent")?;
    }
    if let Some(resources) = &response.launch_resources {
        writeln!(
            out,
            "Launch resources: branch={} cwd={} reused={}",
            resources.branch.as_deref().unwrap_or("unknown"),
            resources
                .cwd
                .as_deref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "unknown".into()),
            resources.reused,
        )
        .context("cannot write partial launch resources")?;
        if let Some(tab) = resources.tab_id {
            writeln!(out, "Requested tab: {tab}").context("cannot write requested tab")?;
        }
        if let Some(tab) = resources.created_tab_id {
            writeln!(out, "Created tab retained or uncertain: {tab}")
                .context("cannot write retained tab")?;
        }
    }
    for status in &response.agents {
        writeln!(
            out,
            "{}  {}  {}  {}  {}",
            status.pane_id,
            status.agent.kind,
            status
                .program_status
                .current
                .as_ref()
                .map(|r| r.state().as_str().to_owned())
                .unwrap_or_else(|| status.agent.state.to_string().to_lowercase()),
            status.agent.source.to_string().to_lowercase(),
            status.session
        )
        .context("cannot write agent status")?;
        if let Some(record) = &status.program_status.current {
            writeln!(
                out,
                "  program_status: {}  kind: {}  progress: {}  message: {}",
                record.state().as_str(),
                record.kind.map(|kind| kind.as_str()).unwrap_or("-"),
                record
                    .progress
                    .map(|p| format!("{p}%"))
                    .unwrap_or_else(|| "-".into()),
                record.msg.as_deref().unwrap_or("-")
            )
            .context("cannot write reported program status")?;
        }
        writeln!(
            out,
            "  ready: {}  status_available: {}  prompt_supported: {}  is_suppressed: {}",
            status.ready, status.status_available, status.prompt_supported, status.is_suppressed
        )
        .context("cannot write agent readiness")?;
        writeln!(
            out,
            "  input_revision: {}  clear_draft_supported: {}",
            status
                .input_revision
                .map(|revision| revision.to_string())
                .unwrap_or_else(|| "unknown".into()),
            status.clear_draft_supported
        )
        .context("cannot write draft clearing status")?;
        if let Some(reason) = status.not_ready_reason {
            writeln!(out, "  not_ready_reason: {reason}")
                .context("cannot write readiness reason")?;
        }
        if let Some(readiness) = &status.readiness {
            let failures = readiness.failures();
            if !failures.is_empty() {
                writeln!(out, "  readiness_failures: {}", failures.join(", "))
                    .context("cannot write readiness failures")?;
            }
        }
        for (label, value) in [
            ("cwd", status.cwd.as_deref()),
            ("branch", status.branch.as_deref()),
            ("conversation", status.agent.session_id.as_deref()),
            ("run", status.agent.run_id.as_deref()),
            ("waiting", status.agent.waiting_on.as_deref()),
        ] {
            if let Some(value) = value {
                writeln!(out, "  {label}: {value}").context("cannot write agent details")?;
            }
        }
        if status.agent.state == yinz_types::agent::AgentState::Waiting {
            if let Some(reason) = status.agent.wait_reason {
                writeln!(out, "  wait_reason: {reason}")
                    .context("cannot write agent wait reason")?;
            }
            writeln!(out, "  needs_person: {}", status.agent.wait_needs_a_person)
                .context("cannot write agent waiting reason")?;
        }
        if status.background {
            writeln!(out, "  background: true").context("cannot write background work")?;
        }
        if !status.background_tasks.is_empty() {
            writeln!(
                out,
                "  background_tasks: {}",
                status.background_tasks.join(", ")
            )
            .context("cannot write background task identities")?;
        }
    }
    if response.retained_submission.is_some() {
        writeln!(out, "Retained completion: the qualified past turn ended; no live agent availability is implied.")
            .context("cannot write retained completion guidance")?;
    }
    if let Some(id) = &response.submission_id {
        writeln!(out, "submission: {id}").context("cannot write submission identity")?;
    }
    if response.outcome != AgentOutcome::Ok {
        let outcome =
            serde_json::to_value(response.outcome).context("cannot encode agent outcome")?;
        writeln!(
            out,
            "{} (acknowledged: {})",
            outcome.as_str().unwrap_or("unknown"),
            response.acknowledged
        )
        .context("cannot write agent outcome")?;
    }
    if let Some(message) = &response.message {
        writeln!(out, "{message}").context("cannot write agent message")?;
    }
    if let Some(status) = response.agents.first().filter(|_| response.background) {
        writeln!(
            out,
            "Background work is still running. `yinz agent wait {} --until idle` returns its final answer.",
            status.pane_id
        )
        .context("cannot write background work guidance")?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "unit/agent.rs"]
mod tests;

fn launch_with_theme(
    paths: &yinz_runtime::RuntimePaths,
    kind: &str,
    program: &Path,
    args: &[String],
) -> Result<i32> {
    yinz_process::agent_theme::launch(kind, program, args, paths.socket_dir())
}
