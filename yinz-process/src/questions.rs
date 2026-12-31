//! Ephemeral question and permission endpoints owned by live provider requests. Nothing is
//! replayed from history. The owning screen supplies the endpoint reference for web callers.
//!
//! A local request registers with its pane's supervisor. A hook on an SSH host registers with
//! that machine's broker, which offers the question to the session that has the pane. See
//! `pty_host::remote::questions`.
use crate::pty_host::protocol::{self, read_msg, write_msg, ServerToHostMsg};
use anyhow::ensure;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncReadExt, net::UnixStream as AsyncStream};
use yinz_runtime::errors::prelude::*;
use yinz_types::agent::provider::valid_kind;
use yinz_types::internal_ids::{ProcessId, SupervisorId};

pub(crate) const MAX_REGISTRATIONS: usize = 32;
pub(crate) const LIMIT: usize = 64 * 1024;
// A native answer can include labels from the group and text from the submission.
const ANSWER_LIMIT: usize = LIMIT * 2;
const TIMEOUT: Duration = Duration::from_secs(3);
const PERMISSION_TOO_LARGE: &str = "the permission request exceeds 64 KiB";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    #[serde(default)]
    pub description: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    #[serde(default)]
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<Choice>,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub custom: bool,
    #[serde(default)]
    pub secret: bool,
}

/// One question group, or one request to use a tool, that a hook offers for its own pane and
/// conversation.
///
/// `kind` and `conversation` are the hook's claim. A lookup names the identity that the owning
/// session has for the pane, so a group with any other claim is never shown or answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HookQuestion {
    pub kind: String,
    pub conversation: String,
    pub token: String,
    pub questions: Vec<Question>,
    /// Set instead of `questions`. No peer is sent one that it does not know: see
    /// `QuestionRequest::OpenPermission` and `permissions` in the remote protocol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<PermissionPrompt>,
}

impl HookQuestion {
    pub(crate) fn new(kind: &str, conversation: &str, questions: Vec<Question>) -> Self {
        Self {
            kind: kind.into(),
            conversation: conversation.into(),
            token: uuid::Uuid::new_v4().simple().to_string(),
            questions,
            permission: None,
        }
    }

    pub(crate) fn for_tool(kind: &str, conversation: &str, name: String, input: Value) -> Self {
        Self {
            permission: Some(PermissionPrompt::Tool { name, input }),
            ..Self::new(kind, conversation, Vec::new())
        }
    }

    /// What this is, for a message about a peer that cannot take it.
    pub(crate) fn plural(&self) -> &'static str {
        match self.permission {
            Some(_) => "permission requests",
            None => "questions",
        }
    }

    /// Everything that can be judged without knowing the pane. The error is meant for the hook.
    pub(crate) fn check(&self) -> std::result::Result<(), &'static str> {
        let mut ids = HashSet::new();
        if !valid_kind(&self.kind) {
            return Err("the agent kind is invalid");
        }
        if self.conversation.trim().is_empty() || self.conversation.chars().any(char::is_control) {
            return Err("the conversation ID is invalid");
        }
        if uuid::Uuid::parse_str(&self.token).is_err() {
            return Err("the token is invalid");
        }
        match &self.permission {
            None if self.questions.is_empty() => return Err("the question group is empty"),
            None => {},
            Some(_) if !self.questions.is_empty() => {
                return Err("a permission request cannot have questions")
            },
            Some(PermissionPrompt::Plan { .. }) => {
                return Err("a hook can only request permission for a tool")
            },
            Some(PermissionPrompt::Tool { name, .. })
                if name.trim().is_empty() || name.chars().any(char::is_control) =>
            {
                return Err("the tool name is invalid")
            },
            Some(prompt) if !prompt.fits() => return Err(PERMISSION_TOO_LARGE),
            Some(_) => {},
        }
        for question in &self.questions {
            if question.id.is_empty() || !ids.insert(&question.id) {
                return Err("each question needs an ID of its own");
            }
            if question.question.trim().is_empty() {
                return Err("each question needs text");
            }
            if question.options.is_empty() && !question.custom {
                return Err("each question needs options or a custom answer");
            }
        }
        if !serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() < LIMIT) {
            return Err(match self.permission {
                Some(_) => PERMISSION_TOO_LARGE,
                None => "the question group exceeds 64 KiB",
            });
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub id: String,
    pub choices: Vec<usize>,
    pub text: Option<String>,
}
impl Answer {
    pub fn valid_shape(&self) -> bool {
        let mut choices = HashSet::new();
        self.choices.iter().all(|index| choices.insert(index))
            && self
                .text
                .as_ref()
                .map_or(!self.choices.is_empty(), |text| !text.trim().is_empty())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub token: String,
    pub answers: Vec<Answer>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionSubmission {
    token: String,
    decision: PermissionDecision,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum PromptSubmission {
    Question(Submission),
    Permission(PermissionSubmission),
}

impl PromptSubmission {
    pub fn token(&self) -> &str {
        match self {
            Self::Question(submission) => &submission.token,
            Self::Permission(submission) => &submission.token,
        }
    }

    pub fn fits(&self) -> Result<bool> {
        Ok(serde_json::to_vec(self)
            .context("measure question submission")?
            .len()
            <= LIMIT)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PermissionPrompt {
    Tool { name: String, input: Value },
    Plan { plan: String },
}

impl PermissionPrompt {
    pub(crate) fn fits(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|bytes| bytes.len() < LIMIT - 256)
    }
}

pub fn parse(kind: &str, raw: &Value) -> Option<Vec<Question>> {
    let mut ids = HashSet::new();
    let questions = raw
        .as_array()?
        .iter()
        .map(|q| {
            let question = q["question"].as_str()?;
            let claude = kind == "claude";
            let id = if claude { question } else { q["id"].as_str()? };
            if id.is_empty() || question.trim().is_empty() || !ids.insert(id) {
                return None;
            }
            let options: Vec<Choice> = if q["options"].is_null() && !claude {
                vec![]
            } else {
                serde_json::from_value(q["options"].clone()).ok()?
            };
            Some(Question {
                id: id.into(),
                header: q["header"].as_str()?.into(),
                question: question.into(),
                custom: claude || options.is_empty() || q["isOther"] == true,
                options,
                multiple: claude && q["multiSelect"] == true,
                secret: !claude && q["isSecret"] == true,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    (!questions.is_empty() && serde_json::to_vec(&questions).ok()?.len() < LIMIT - 256)
        .then_some(questions)
}

/// `native` names the provider whose own request is being answered. A hook that asked through
/// `yinz agent question` gets the choices and the typed text apart, whatever its kind.
fn encode_answers(
    native: Option<&str>,
    questions: &[Question],
    answers: &[Answer],
) -> Option<Value> {
    if answers.len() != questions.len() {
        return None;
    }
    let mut encoded = serde_json::Map::new();
    for (q, a) in questions.iter().zip(answers) {
        if a.id != q.id || !a.valid_shape() {
            return None;
        }
        let mut labels = vec![];
        for i in &a.choices {
            labels.push(q.options.get(*i)?.label.clone());
        }
        let Some(kind) = native else {
            if (a.text.is_some() && !q.custom)
                || (!q.multiple && labels.len() + usize::from(a.text.is_some()) != 1)
            {
                return None;
            }
            encoded.insert(q.id.clone(), json!({"choices":labels,"text":a.text}));
            continue;
        };
        if let Some(text) = &a.text {
            if !q.custom {
                return None;
            }
            labels.push(if kind == "codex" {
                format!("user_note: {text}")
            } else {
                text.clone()
            });
        }
        if !q.multiple && labels.len() != 1 {
            return None;
        }
        encoded.insert(
            q.id.clone(),
            if kind == "claude" {
                json!(labels.join(", "))
            } else {
                json!({"answers":labels})
            },
        );
    }
    Some(Value::Object(encoded))
}

/// Named-socket requests handled by the local pane supervisor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum QuestionRequest {
    Register {
        kind: String,
        conversation: String,
        token: String,
        questions: Vec<Question>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission: Option<PermissionPrompt>,
    },
    /// From `yinz agent question`. Always answered, unlike `Register`. An older supervisor
    /// hangs up instead, which tells the hook that it cannot take the question.
    Open(HookQuestion),
    /// The same from `yinz agent permission`. Apart from `Open`, so that a supervisor that knows
    /// only questions hangs up here too.
    OpenPermission(HookQuestion),
    Query {
        kind: String,
        conversation: String,
        submission: Option<PromptSubmission>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_permissions: bool,
    },
}

/// What a supervisor or broker says to an `Open`. The answer follows on the same connection. If
/// that ends without one, the question has been withdrawn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OpenReply {
    Registered,
    Refused(String),
}

struct Registration<P> {
    kind: String,
    conversation: String,
    token: String,
    questions: Vec<Question>,
    permission: Option<PermissionPrompt>,
    /// The provider's own request, answered in the provider's own encoding.
    native: bool,
    provider: P,
}

/// What became of a lookup or a submission.
pub(crate) enum Routed<P> {
    Reply(Value),
    /// The submission was accepted, and its registration is gone.
    Accepted {
        token: String,
        provider: P,
        answer: Value,
    },
}

/// The open prompts of one pane. `P` is what delivers an answer.
pub(crate) struct QuestionRegistry<P = UnixStream> {
    registrations: Vec<Registration<P>>,
}

impl<P> Default for QuestionRegistry<P> {
    fn default() -> Self {
        Self {
            registrations: Vec::new(),
        }
    }
}

impl<P> QuestionRegistry<P> {
    pub(crate) fn len(&self) -> usize {
        self.registrations.len()
    }

    pub(crate) fn provider(&self, index: usize) -> &P {
        &self.registrations[index].provider
    }

    pub(crate) fn retire(&mut self, index: usize) {
        self.registrations.remove(index);
    }

    pub(crate) fn withdraw(&mut self, token: &str) {
        self.registrations.retain(|r| r.token != token);
    }

    pub(crate) fn clear(&mut self) {
        self.registrations.clear();
    }

    /// Add a hook's question. Returns why not, for the hook, together with its provider.
    pub(crate) fn open(
        &mut self,
        question: HookQuestion,
        provider: P,
    ) -> std::result::Result<&P, (&'static str, P)> {
        let checked = if self.len() >= MAX_REGISTRATIONS {
            Err(REGISTRY_FULL)
        } else {
            question.check()
        };
        if let Err(reason) = checked {
            return Err((reason, provider));
        }
        let index = self.registrations.len();
        self.registrations.push(Registration {
            kind: question.kind,
            conversation: question.conversation,
            token: question.token,
            questions: question.questions,
            permission: question.permission,
            native: false,
            provider,
        });
        Ok(&self.registrations[index].provider)
    }

    /// Look up the open prompt of a conversation, or answer the one that the submission names.
    pub(crate) fn route(
        &mut self,
        kind: &str,
        conversation: &str,
        submission: Option<PromptSubmission>,
        include_permissions: bool,
    ) -> Result<Routed<P>> {
        let index = self.registrations.iter().position(|r| {
            r.kind == kind
                && r.conversation == conversation
                && (include_permissions || r.permission.is_none())
                && submission.as_ref().is_none_or(|s| s.token() == r.token)
        });
        let Some(index) = index else {
            return Ok(Routed::Reply(if submission.is_some() {
                json!({"error":"This prompt has closed."})
            } else {
                Value::Null
            }));
        };
        let registration = &self.registrations[index];
        let Some(submission) = submission else {
            return Ok(Routed::Reply(match &registration.permission {
                Some(permission) => json!({"token":registration.token,"permission":permission}),
                None => json!({"token":registration.token,"questions":registration.questions}),
            }));
        };
        let answer = if !submission.fits()? {
            None
        } else {
            match (submission, &registration.permission) {
                (PromptSubmission::Question(submission), None) => encode_answers(
                    registration.native.then_some(kind),
                    &registration.questions,
                    &submission.answers,
                ),
                (PromptSubmission::Permission(submission), Some(_)) => {
                    Some(json!(submission.decision))
                },
                _ => None,
            }
        };
        let Some(answer) = answer else {
            return Ok(Routed::Reply(json!({"invalid":true})));
        };
        let Registration {
            token, provider, ..
        } = self.registrations.remove(index);
        Ok(Routed::Accepted {
            token,
            provider,
            answer,
        })
    }
}

impl QuestionRegistry {
    /// The supervisor owns the register/query ordering. An accepted submission
    /// takes its provider stream out of the registry before waiting for its ack.
    ///
    /// `pane` is the root process of the pane while it is running.
    pub(crate) fn handle(
        &mut self,
        request: QuestionRequest,
        mut client: UnixStream,
        pane: Option<ProcessId>,
    ) -> Result<()> {
        match request {
            QuestionRequest::Register {
                kind,
                conversation,
                token,
                questions,
                permission,
            } => {
                ensure!(
                    pane.is_some_and(|pane| peer_runs_in(&client, pane)),
                    "question registration came from outside the pane"
                );
                ensure!(self.len() < MAX_REGISTRATIONS, "question registry is full");
                ensure!(
                    valid_kind(&kind)
                        && !conversation.is_empty()
                        && uuid::Uuid::parse_str(&token).is_ok()
                        && match &permission {
                            // Only Claude has a plan to approve, and its own encoding for that.
                            Some(PermissionPrompt::Plan { .. }) if kind != "claude" => false,
                            Some(prompt) => questions.is_empty() && prompt.fits(),
                            None =>
                                !questions.is_empty()
                                    && serde_json::to_vec(&questions)
                                        .context("measure question group")?
                                        .len()
                                        < LIMIT,
                        },
                    "invalid question registration"
                );
                self.registrations.push(Registration {
                    kind,
                    conversation,
                    token,
                    questions,
                    permission,
                    native: true,
                    provider: client,
                });
                Ok(())
            },
            QuestionRequest::Open(question) | QuestionRequest::OpenPermission(question) => {
                let token = question.token.clone();
                let refused = match pane {
                    None => Err(("the pane's process has exited", client)),
                    Some(pane) if !peer_runs_in(&client, pane) => Err((NOT_IN_PANE, client)),
                    Some(_) => self.open(question, client).map(|mut client| {
                        write_msg(&mut client, &OpenReply::Registered)
                            .context("confirm question registration")
                    }),
                };
                match refused {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => {
                        self.withdraw(&token);
                        Err(error)
                    },
                    Err((reason, mut client)) => {
                        write_msg(&mut client, &OpenReply::Refused(reason.into()))
                            .context("refuse question registration")
                    },
                }
            },
            QuestionRequest::Query {
                kind,
                conversation,
                submission,
                include_permissions,
            } => match self.route(&kind, &conversation, submission, include_permissions)? {
                Routed::Reply(reply) => {
                    write_msg(&mut client, &reply).context("answer question lookup")
                },
                Routed::Accepted {
                    mut provider,
                    answer,
                    ..
                } => {
                    std::thread::Builder::new()
                        .name("question-answer".into())
                        .spawn(move || {
                            deliver(&mut provider, &answer)
                                .and_then(|()| {
                                    write_msg(&mut client, &true)
                                        .context("acknowledge question submission")
                                })
                                .non_fatal();
                        })
                        .context("start question answer relay")?;
                    Ok(())
                },
            },
        }
    }
}

pub(crate) const REGISTRY_FULL: &str =
    "the pane already has 32 open questions and permission requests";
pub(crate) const NOT_IN_PANE: &str = "only a process running in the pane can ask for it";

/// Whether the process at the other end of `stream` is `root` or descends from it.
///
/// The kernel names the process, translated out of any sandbox's PID namespace. Yinz's Codex relay
/// passes as well: it launches the agent, but from inside the pane. This process itself never
/// connects to its own socket except when a test hosts both ends.
pub(crate) fn peer_runs_in(stream: &UnixStream, root: ProcessId) -> bool {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    let Some(peer) = peer_pid(stream) else {
        return false;
    };
    if peer == std::process::id() {
        return true;
    }
    let root = Pid::from_u32(root.get());
    let mut pid = Pid::from_u32(peer);
    let mut system = System::new();
    for _ in 0..64 {
        if pid == root {
            return true;
        }
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing(),
        );
        let Some(parent) = system.process(pid).and_then(|process| process.parent()) else {
            return false;
        };
        pid = parent;
    }
    false
}

fn peer_pid(stream: &UnixStream) -> Option<u32> {
    use nix::sys::socket::{getsockopt, sockopt};
    #[cfg(target_vendor = "apple")]
    let pid = getsockopt(stream, sockopt::LocalPeerPid).ok()?;
    #[cfg(not(target_vendor = "apple"))]
    let pid = getsockopt(stream, sockopt::PeerCredentials).ok()?.pid();
    u32::try_from(pid).ok().filter(|pid| *pid > 0)
}

/// Send an answer to the hook that asked, and wait until it says that it has used it.
pub(crate) fn deliver(provider: &mut UnixStream, answer: &Value) -> Result<()> {
    provider
        .set_write_timeout(Some(TIMEOUT))
        .context("bound provider write")?;
    provider
        .set_read_timeout(Some(TIMEOUT))
        .context("bound provider acknowledgement")?;
    let bytes = serde_json::to_vec(answer).context("encode provider answer")?;
    provider.write_all(&bytes).context("send provider answer")?;
    provider
        .shutdown(std::net::Shutdown::Write)
        .context("finish provider answer")?;
    let mut ack = [0; 4];
    provider
        .read_exact(&mut ack)
        .context("read provider acknowledgement")?;
    ensure!(&ack == b"true", "unexpected provider acknowledgement");
    Ok(())
}

/// The socket behind an endpoint reference: a supervisor's 12 digits, or those of a remote pane's
/// endpoint in its owning session.
fn endpoint_path(sockets: &Path, reference: &str) -> Result<PathBuf> {
    let (remote, id) = match reference.strip_prefix('q') {
        Some(id) => (true, id),
        None => (false, reference),
    };
    ensure!(
        id.len() == 12 && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid question owner"
    );
    Ok(if remote {
        crate::pty_host::remote::questions::endpoint_path(sockets, reference)
    } else {
        protocol::socket_path(sockets, &SupervisorId::new(id))
    })
}

fn connect(sockets: &Path, reference: &str) -> Result<UnixStream> {
    let path = endpoint_path(sockets, reference)?;
    let stream =
        yinz_ipc::consts::ipc_connect_unix(&path).context("connect to question supervisor")?;
    stream
        .set_write_timeout(Some(TIMEOUT))
        .context("bound question write")?;
    stream
        .set_read_timeout(Some(TIMEOUT))
        .context("bound question read")?;
    Ok(stream)
}

pub struct Pending {
    stream: AsyncStream,
    token: String,
}

impl Pending {
    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn open(
        sockets: &Path,
        reference: &str,
        kind: &str,
        conversation: &str,
        questions: Vec<Question>,
    ) -> Result<Self> {
        Self::register(sockets, reference, kind, conversation, questions, None)
    }

    pub(crate) fn open_permission(
        sockets: &Path,
        reference: &str,
        kind: &str,
        conversation: &str,
        permission: PermissionPrompt,
    ) -> Result<Self> {
        Self::register(
            sockets,
            reference,
            kind,
            conversation,
            Vec::new(),
            Some(permission),
        )
    }

    fn register(
        sockets: &Path,
        reference: &str,
        kind: &str,
        conversation: &str,
        questions: Vec<Question>,
        permission: Option<PermissionPrompt>,
    ) -> Result<Self> {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let mut stream = connect(sockets, reference)?;
        let registration = QuestionRequest::Register {
            kind: kind.into(),
            conversation: conversation.into(),
            token: token.clone(),
            questions,
            permission,
        };
        write_msg(&mut stream, &ServerToHostMsg::Question(registration))
            .context("register provider question")?;
        stream
            .set_nonblocking(true)
            .context("enable async question delivery")?;
        Ok(Self {
            stream: AsyncStream::from_std(stream).context("watch registered question")?,
            token,
        })
    }

    pub async fn wait(mut self) -> Result<(Value, AsyncStream)> {
        let mut buf = Vec::new();
        (&mut self.stream)
            .take(ANSWER_LIMIT as u64 + 1)
            .read_to_end(&mut buf)
            .await
            .context("receive provider answer")?;
        ensure!(buf.len() <= ANSWER_LIMIT, "oversized provider answer");
        let answer = serde_json::from_slice(&buf).context("decode provider answer")?;
        Ok((answer, self.stream))
    }
}

pub fn request(
    sockets: &Path,
    reference: &str,
    kind: &str,
    conversation: &str,
    submission: Option<&Submission>,
) -> Result<Value> {
    query(
        sockets,
        reference,
        kind,
        conversation,
        submission.cloned().map(PromptSubmission::Question),
        false,
    )
}

pub fn request_prompt(
    sockets: &Path,
    reference: &str,
    kind: &str,
    conversation: &str,
    submission: Option<PromptSubmission>,
) -> Result<Value> {
    query(sockets, reference, kind, conversation, submission, true)
}

fn query(
    sockets: &Path,
    reference: &str,
    kind: &str,
    conversation: &str,
    submission: Option<PromptSubmission>,
    include_permissions: bool,
) -> Result<Value> {
    let mut stream = connect(sockets, reference)?;
    let query = QuestionRequest::Query {
        kind: kind.into(),
        conversation: conversation.into(),
        submission,
        include_permissions,
    };
    write_msg(&mut stream, &ServerToHostMsg::Question(query)).context("query provider question")?;
    read_msg(&mut stream)
        .context("read question reply")?
        .context("supervisor closed question connection")
}

/// How `yinz agent question` or `yinz agent permission` ended, as it is printed for the hook.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum HookOutcome {
    Answered {
        answers: Value,
    },
    /// The user allowed the tool, this once. Nothing else means that.
    Allowed,
    Denied,
    /// The request was registered, and closed without an answer.
    Withdrawn,
    /// The request was never registered.
    Unavailable {
        message: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookInput {
    questions: Vec<HookInputQuestion>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookInputQuestion {
    id: String,
    #[serde(default)]
    header: String,
    question: String,
    #[serde(default)]
    options: Vec<Choice>,
    #[serde(default)]
    multiple: bool,
    /// Defaults to true for a question without options.
    custom: Option<bool>,
    #[serde(default)]
    secret: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HookInputTool {
    tool: String,
    input: Value,
}

/// `what` is what the hook writes, for its errors.
fn read_input(input: impl Read, what: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read the {what}"))?;
    ensure!(bytes.len() <= LIMIT, "the {what} exceeds 64 KiB");
    Ok(bytes)
}

fn hook_questions(input: impl Read) -> Result<Vec<Question>> {
    let bytes = read_input(input, "question group")?;
    let input: HookInput = serde_json::from_slice(&bytes).context("invalid question group")?;
    Ok(input
        .questions
        .into_iter()
        .map(|q| Question {
            id: q.id,
            header: q.header,
            question: q.question,
            custom: q.custom.unwrap_or(q.options.is_empty()),
            options: q.options,
            multiple: q.multiple,
            secret: q.secret,
        })
        .collect())
}

/// The user decides on what the web app shows, so input that a `Value` does not hold as the hook
/// wrote it is refused: a repeated key, of which only the last value is left, a rounded number, or
/// serde_json's own key for a raw value, which a `Value` replaces with the JSON in its text.
fn hook_tool(json: &[u8]) -> Result<HookInputTool> {
    // First, because the parser does not name a number that is out of its range.
    check_numbers(json)?;
    // Before the tool, because its parser does not name a raw value's key.
    serde_json::from_slice::<ExactKeys>(json)?;
    Ok(serde_json::from_slice(json)?)
}

/// Check every number in `json`, which may still turn out to be invalid.
fn check_numbers(json: &[u8]) -> Result<()> {
    let mut rest = json;
    while let Some((&first, after)) = rest.split_first() {
        rest = match first {
            b'"' => after_string(after),
            b'-' | b'0'..=b'9' => {
                let end = rest
                    .iter()
                    .position(|byte| {
                        !matches!(byte, b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                    })
                    .unwrap_or(rest.len());
                let (number, after) = rest.split_at(end);
                check_number(std::str::from_utf8(number).context("read a number")?)?;
                after
            },
            _ => after,
        };
    }
    Ok(())
}

/// What follows a JSON string, given what follows its opening quote.
fn after_string(mut rest: &[u8]) -> &[u8] {
    loop {
        rest = match rest {
            [b'\\', _, after @ ..] => after,
            [b'"', after @ ..] => return after,
            [_, after @ ..] => after,
            [] => return rest,
        };
    }
}

fn check_number(written: &str) -> Result<()> {
    let shown = serde_json::from_str::<serde_json::Number>(written)
        .with_context(|| format!("cannot read the number {written}"))?
        .to_string();
    ensure!(
        decimal(written) == decimal(&shown),
        "the number {written} would be shown as {shown}"
    );
    Ok(())
}

/// The value of a JSON number: its sign, its digits without outer zeros, and the power of ten of
/// the last one. `None` for an exponent that no digits in a request can make up for.
fn decimal(number: &str) -> Option<(bool, String, i64)> {
    let (mantissa, exponent) = number.split_once(['e', 'E']).unwrap_or((number, "0"));
    let (negative, mantissa) = match mantissa.strip_prefix('-') {
        Some(mantissa) => (true, mantissa),
        None => (false, mantissa),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{whole}{fraction}");
    let digits = digits.trim_start_matches('0');
    let significant = digits.trim_end_matches('0');
    if significant.is_empty() {
        return Some((false, String::new(), 0));
    }
    let power = exponent
        .parse::<i64>()
        .ok()?
        .checked_sub(i64::try_from(fraction.len()).ok()?)?
        .checked_add(i64::try_from(digits.len() - significant.len()).ok()?)?;
    Some((negative, significant.to_owned(), power))
}

/// The key that serde_json reads as a raw value with its `raw_value` feature, which other crates
/// of the workspace enable. It does not export the name.
const RAW_VALUE_KEY: &str = "$serde_json::private::RawValue";

/// Any JSON value in which no object repeats a key or has a raw value's key.
struct ExactKeys;

impl<'de> Deserialize<'de> for ExactKeys {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        deserializer.deserialize_any(Self)
    }
}

impl<'de> serde::de::Visitor<'de> for ExactKeys {
    type Value = Self;

    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_bool<E>(self, _: bool) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_i64<E>(self, _: i64) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_u64<E>(self, _: u64) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_f64<E>(self, _: f64) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_str<E>(self, _: &str) -> std::result::Result<Self, E> {
        Ok(self)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        mut items: A,
    ) -> std::result::Result<Self, A::Error> {
        while items.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut fields: A,
    ) -> std::result::Result<Self, A::Error> {
        let mut keys = HashSet::new();
        while let Some(key) = fields.next_key::<String>()? {
            if key == RAW_VALUE_KEY {
                return Err(serde::de::Error::custom(format_args!(
                    "the key {key:?} is reserved"
                )));
            }
            if keys.contains(&key) {
                return Err(serde::de::Error::custom(format_args!(
                    "the key {key:?} is repeated"
                )));
            }
            keys.insert(key);
            fields.next_value::<Self>()?;
        }
        Ok(self)
    }
}

/// Where a hook registers: this machine's broker in a pane of an SSH session, and otherwise the
/// supervisor of its pane.
#[derive(Debug, Clone)]
pub enum HookRoute {
    Broker { token: String },
    Supervisor { reference: String },
}

impl HookRoute {
    /// A remote pane has a supervisor as well, but no web server can ask that one.
    pub fn from_env() -> Option<Self> {
        let var = |name| std::env::var(name).ok().filter(|value| !value.is_empty());
        var(crate::pty_host::remote::broker::PANE_TOKEN_ENV)
            .map(|token| Self::Broker { token })
            .or_else(|| {
                var(crate::pty_host::PANE_REF_ENV_KEY)
                    .map(|reference| Self::Supervisor { reference })
            })
    }

    fn open(&self, sockets: &Path, question: HookQuestion) -> Result<UnixStream> {
        let plural = question.plural();
        let (stream, reply) = match self {
            Self::Broker { token } => {
                crate::pty_host::remote::broker::open_question(sockets, token, question)?
            },
            Self::Supervisor { reference } => {
                let mut stream = connect(sockets, reference)?;
                let request = match question.permission {
                    Some(_) => QuestionRequest::OpenPermission(question),
                    None => QuestionRequest::Open(question),
                };
                write_msg(&mut stream, &ServerToHostMsg::Question(request))
                    .with_context(|| format!("register {plural}"))?;
                let reply = read_msg(&mut stream).ok().flatten().with_context(|| {
                    format!("this pane was started by a Yinz that cannot take {plural}")
                })?;
                (stream, reply)
            },
        };
        match reply {
            OpenReply::Registered => Ok(stream),
            OpenReply::Refused(reason) => Err(anyhow!(reason)),
        }
    }
}

/// `yinz agent question`: offer the group on `input` until it is answered or withdrawn, and
/// print the outcome. Whoever answered hears of it only after it has been printed.
pub fn ask_from_hook(
    sockets: &Path,
    route: Option<HookRoute>,
    kind: &str,
    conversation: &str,
    input: impl Read,
    output: impl Write,
) -> Result<HookOutcome> {
    offer_from_hook(
        sockets,
        route,
        || {
            Ok(HookQuestion::new(
                kind,
                conversation,
                hook_questions(input)?,
            ))
        },
        |answers| Some(HookOutcome::Answered { answers }),
        output,
    )
}

/// `yinz agent permission`: the same for the use of the tool on `input`.
pub fn request_permission_from_hook(
    sockets: &Path,
    route: Option<HookRoute>,
    kind: &str,
    conversation: &str,
    input: impl Read,
    output: impl Write,
) -> Result<HookOutcome> {
    offer_from_hook(
        sockets,
        route,
        || {
            let bytes = read_input(input, "permission request")?;
            let HookInputTool { tool, input } =
                hook_tool(&bytes).context("invalid permission request")?;
            Ok(HookQuestion::for_tool(kind, conversation, tool, input))
        },
        |answer| permission_outcome(&answer),
        output,
    )
}

/// Only the exact words count. Serde would also take `{"allow":null}` for the decision.
fn permission_outcome(answer: &Value) -> Option<HookOutcome> {
    match answer.as_str()? {
        "allow" => Some(HookOutcome::Allowed),
        "deny" => Some(HookOutcome::Denied),
        _ => None,
    }
}

/// An answer that `decode` does not know is not confirmed, and ends like a withdrawal.
fn offer_from_hook(
    sockets: &Path,
    route: Option<HookRoute>,
    request: impl FnOnce() -> Result<HookQuestion>,
    decode: impl FnOnce(Value) -> Option<HookOutcome>,
    mut output: impl Write,
) -> Result<HookOutcome> {
    // A hook that is killed leaves this process behind, with another parent.
    let hook = nix::unistd::getppid();
    let opened = route
        .context("this process does not run in a Yinz pane")
        .and_then(|route| {
            let question = request()?;
            question.check().map_err(|reason| anyhow!(reason))?;
            route.open(sockets, question)
        });
    let (outcome, stream) = match opened {
        Ok(mut stream) => {
            let answer = wait_for_answer(&mut stream, || nix::unistd::getppid() == hook)?;
            match answer.and_then(decode) {
                Some(outcome) => (outcome, Some(stream)),
                None => (HookOutcome::Withdrawn, None),
            }
        },
        Err(error) => {
            let message = format!("{error:#}");
            (HookOutcome::Unavailable { message }, None)
        },
    };
    let mut line = serde_json::to_vec(&outcome).context("encode the outcome")?;
    line.push(b'\n');
    output
        .write_all(&line)
        .and_then(|()| output.flush())
        .context("print the outcome")?;
    if let Some(mut stream) = stream {
        stream
            .write_all(b"true")
            .context("confirm the answer")
            .non_fatal();
    }
    Ok(outcome)
}

/// How often a waiting hook command looks whether its hook is still there.
const HOOK_CHECK_MS: u16 = 250;

fn wait_for_answer(
    stream: &mut UnixStream,
    hook_is_alive: impl Fn() -> bool,
) -> Result<Option<Value>> {
    use nix::{
        errno::Errno,
        poll::{poll, PollFd, PollFlags},
    };
    use std::os::fd::AsFd;
    loop {
        if !hook_is_alive() {
            return Ok(None);
        }
        let mut ready = [PollFd::new(stream.as_fd(), PollFlags::POLLIN)];
        match poll(&mut ready, HOOK_CHECK_MS) {
            Ok(0) | Err(Errno::EINTR) => continue,
            Ok(_) => break,
            Err(error) => return Err(error).context("wait for the answer"),
        }
    }
    let mut bytes = Vec::new();
    // Part of an answer, from a peer that went away, is no answer.
    let read = stream
        .take(ANSWER_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .is_ok_and(|read| read <= ANSWER_LIMIT);
    Ok(read
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten()
        .filter(|_| hook_is_alive()))
}

#[cfg(test)]
#[path = "unit/questions_tests.rs"]
mod tests;
