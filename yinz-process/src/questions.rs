//! Ephemeral question endpoints owned by native provider requests. Nothing is replayed
//! from history. The owning screen supplies the supervisor identity for web callers.
use crate::pty_host::protocol::{self, read_msg, write_msg, ServerToHostMsg};
use anyhow::ensure;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};
use tokio::{io::AsyncReadExt, net::UnixStream as AsyncStream};
use yinz_runtime::errors::prelude::*;
use yinz_types::internal_ids::SupervisorId;

const MAX_REGISTRATIONS: usize = 32;
const LIMIT: usize = 64 * 1024;
// A native answer can include labels from the group and text from the submission.
const ANSWER_LIMIT: usize = LIMIT * 2;
const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    pub description: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<Choice>,
    pub multiple: bool,
    pub custom: bool,
    pub secret: bool,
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

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Deserialize, Serialize)]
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

fn encode_answers(kind: &str, questions: &[Question], answers: &[Answer]) -> Option<Value> {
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
    Query {
        kind: String,
        conversation: String,
        submission: Option<PromptSubmission>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        include_permissions: bool,
    },
}

struct Registration {
    kind: String,
    conversation: String,
    token: String,
    questions: Vec<Question>,
    permission: Option<PermissionPrompt>,
    provider: UnixStream,
}

#[derive(Default)]
pub(crate) struct QuestionRegistry {
    registrations: Vec<Registration>,
}

impl QuestionRegistry {
    pub(crate) fn len(&self) -> usize {
        self.registrations.len()
    }

    pub(crate) fn provider(&self, index: usize) -> &UnixStream {
        &self.registrations[index].provider
    }

    pub(crate) fn retire(&mut self, index: usize) {
        self.registrations.remove(index);
    }

    /// The supervisor owns the register/query ordering. An accepted submission
    /// takes its provider stream out of the registry before waiting for its ack.
    pub(crate) fn handle(
        &mut self,
        request: QuestionRequest,
        mut client: UnixStream,
    ) -> Result<()> {
        match request {
            QuestionRequest::Register {
                kind,
                conversation,
                token,
                questions,
                permission,
            } => {
                ensure!(self.len() < MAX_REGISTRATIONS, "question registry is full");
                ensure!(
                    matches!(kind.as_str(), "claude" | "codex")
                        && !conversation.is_empty()
                        && uuid::Uuid::parse_str(&token).is_ok()
                        && match &permission {
                            Some(prompt) =>
                                kind == "claude" && questions.is_empty() && prompt.fits(),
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
                    provider: client,
                });
                Ok(())
            },
            QuestionRequest::Query {
                kind,
                conversation,
                submission,
                include_permissions,
            } => {
                let index = self.registrations.iter().position(|r| {
                    r.kind == kind
                        && r.conversation == conversation
                        && (include_permissions || r.permission.is_none())
                        && submission.as_ref().is_none_or(|s| s.token() == r.token)
                });
                let Some(index) = index else {
                    let absent = if submission.is_some() {
                        json!({"error":"This prompt has closed."})
                    } else {
                        Value::Null
                    };
                    return write_msg(&mut client, &absent).context("report closed question");
                };
                let registration = &self.registrations[index];
                let Some(submission) = submission else {
                    let prompt = match &registration.permission {
                        Some(permission) => {
                            json!({"token":registration.token,"permission":permission})
                        },
                        None => {
                            json!({"token":registration.token,"questions":registration.questions})
                        },
                    };
                    return write_msg(&mut client, &prompt).context("send prompt");
                };
                if !submission.fits()? {
                    return write_msg(&mut client, &json!({"invalid":true}))
                        .context("reject oversized answer");
                }
                let answer = match (submission, &registration.permission) {
                    (PromptSubmission::Question(submission), None) => {
                        encode_answers(&kind, &registration.questions, &submission.answers)
                    },
                    (PromptSubmission::Permission(submission), Some(_)) => {
                        Some(json!(submission.decision))
                    },
                    _ => None,
                };
                let Some(answer) = answer else {
                    return write_msg(&mut client, &json!({"invalid":true}))
                        .context("reject invalid answer");
                };
                let registration = self.registrations.remove(index);
                std::thread::Builder::new()
                    .name("question-answer".into())
                    .spawn(move || {
                        relay_answer(registration.provider, answer, client).non_fatal();
                    })
                    .context("start question answer relay")?;
                Ok(())
            },
        }
    }
}

fn relay_answer(mut provider: UnixStream, answer: Value, mut client: UnixStream) -> Result<()> {
    provider
        .set_write_timeout(Some(TIMEOUT))
        .context("bound provider write")?;
    provider
        .set_read_timeout(Some(TIMEOUT))
        .context("bound provider acknowledgement")?;
    let bytes = serde_json::to_vec(&answer).context("encode provider answer")?;
    provider.write_all(&bytes).context("send provider answer")?;
    provider
        .shutdown(std::net::Shutdown::Write)
        .context("finish provider answer")?;
    let mut ack = [0; 4];
    provider
        .read_exact(&mut ack)
        .context("read provider acknowledgement")?;
    ensure!(&ack == b"true", "unexpected provider acknowledgement");
    write_msg(&mut client, &true).context("acknowledge question submission")
}

fn connect(sockets: &Path, reference: &str) -> Result<UnixStream> {
    ensure!(
        reference.len() == 12 && reference.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid question owner"
    );
    let path = protocol::socket_path(sockets, &SupervisorId::new(reference));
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
        conversation: &str,
        permission: PermissionPrompt,
    ) -> Result<Self> {
        Self::register(
            sockets,
            reference,
            "claude",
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

#[cfg(test)]
#[path = "unit/questions_tests.rs"]
mod tests;
