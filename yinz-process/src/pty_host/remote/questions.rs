//! Questions from hooks on an SSH host, on both ends of the pane's connection. A request to use a
//! tool is one of them here, except that a session can know questions without knowing those.
//!
//! A hook connects to the broker of its own machine, which checks that it runs in the pane and
//! keeps its connection for as long as it waits. The broker offers the question to the attached
//! session, and offers every open one again to each connection that takes the pane over. So a
//! question survives an outage, and moves with the pane to another session.
//!
//! The session is where a question is looked up and answered, on a socket that takes the same
//! requests as a local pane's supervisor. A web server on the same machine can therefore ask any
//! session for it. The session only knows of questions while it is connected and up to date.

use std::collections::HashMap;
use std::io::{self, Read as _};
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::time::Duration;

use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use serde_json::Value;
use yinz_runtime::errors::prelude::*;
use yinz_runtime::shared::ensure_secure_dir;

use super::conn::RemoteConn;
use crate::pty_host::protocol::{read_msg, write_msg, ServerToHostMsg};
use crate::questions::{
    HookQuestion, QuestionRegistry, QuestionRequest, Routed, MAX_REGISTRATIONS, REGISTRY_FULL,
};

/// How long one lookup may hold up the next.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
/// How long an endpoint waits after a failure that can pass, such as too many open files.
const RETRY_WAIT: Duration = Duration::from_millis(100);

// --- on the broker ---

/// Tells the thread that serves a hook what became of its question. The wake end closes with it.
struct Waiting {
    question: HookQuestion,
    answer: Sender<Value>,
    _wake: UnixStream,
}

/// The hook's side of a question that is open on the broker.
pub(super) struct Asked {
    pub(super) answer: Receiver<Value>,
    /// Reaches its end once the question has been answered or withdrawn.
    pub(super) closed: UnixStream,
}

/// The open questions of one pane on the broker.
#[derive(Default)]
pub(super) struct HookQuestions {
    open: Vec<Waiting>,
    /// The connection that has been told of all of them, and hears of every change.
    pub(super) offered_to: Option<u64>,
}

impl HookQuestions {
    pub(super) fn add(&mut self, question: HookQuestion) -> Result<Asked, String> {
        question.check()?;
        if self.open.len() >= MAX_REGISTRATIONS {
            return Err(REGISTRY_FULL.to_owned());
        }
        let (wake, closed) =
            UnixStream::pair().map_err(|error| format!("cannot watch the question: {error}"))?;
        let (answer, answers) = mpsc::channel();
        self.open.push(Waiting {
            question,
            answer,
            _wake: wake,
        });
        Ok(Asked {
            answer: answers,
            closed,
        })
    }

    pub(super) fn all(&self) -> impl Iterator<Item = &HookQuestion> {
        self.open.iter().map(|waiting| &waiting.question)
    }

    /// Returns whether the question was still open.
    pub(super) fn remove(&mut self, token: &str) -> bool {
        let before = self.open.len();
        self.open.retain(|waiting| waiting.question.token != token);
        self.open.len() < before
    }

    /// Hand an answer to the hook's thread. Returns whether the question was still open.
    pub(super) fn answer(&mut self, token: &str, answer: Value) -> bool {
        let Some(index) = self
            .open
            .iter()
            .position(|waiting| waiting.question.token == token)
        else {
            return false;
        };
        self.open.remove(index).answer.send(answer).is_ok()
    }

    pub(super) fn clear(&mut self) {
        self.open.clear();
    }

    pub(super) fn withdraw_permissions(&mut self) {
        self.open
            .retain(|waiting| waiting.question.permission.is_none());
    }
}

/// Wait until a question is closed on this side, or the hook goes away.
pub(super) fn wait_for_end(hook: &UnixStream, asked: &Asked) -> Result<()> {
    loop {
        let mut ready = [
            PollFd::new(hook.as_fd(), PollFlags::POLLIN),
            PollFd::new(asked.closed.as_fd(), PollFlags::POLLIN),
        ];
        match poll(&mut ready, PollTimeout::NONE) {
            Ok(0) | Err(Errno::EINTR) => {},
            Ok(_) => return Ok(()),
            Err(error) => return Err(error).context("wait for an answer to a hook's question"),
        }
    }
}

// --- in the session that has the pane ---

/// What a session knows of the questions of one remote pane.
#[derive(Default)]
pub(super) struct OfferedQuestions {
    registry: QuestionRegistry<()>,
    /// Set once the broker has offered everything that is open. An older broker never does.
    current: bool,
    /// Who waits to hear that an answer has reached the hook.
    submitted: HashMap<String, UnixStream>,
    endpoint: Option<Endpoint>,
}

impl OfferedQuestions {
    pub(super) fn offer(&mut self, question: HookQuestion) {
        self.registry.withdraw(&question.token);
        if let Err((reason, ())) = self.registry.open(question, ()) {
            log::warn!("ignored a question of a remote pane: {reason}");
        }
    }

    pub(super) fn set_current(&mut self) {
        self.current = true;
    }

    pub(super) fn withdraw(&mut self, token: &str) {
        self.registry.withdraw(token);
    }

    /// Forget everything until the broker offers it again. A submission without a result ends
    /// unconfirmed, because nobody can say whether it arrived.
    pub(super) fn disconnect(&mut self) {
        self.current = false;
        self.registry.clear();
        self.submitted.clear();
    }

    pub(super) fn finish(&mut self, token: &str) -> Option<UnixStream> {
        self.submitted.remove(token)
    }

    /// Answer a lookup, or return the accepted answer that has to go to the broker. A client that
    /// asks while nothing is known is hung up on, which it reports as unavailable.
    fn request(
        &mut self,
        request: QuestionRequest,
        mut client: UnixStream,
    ) -> Result<Option<(String, Value)>> {
        let QuestionRequest::Query {
            kind,
            conversation,
            submission,
            include_permissions,
        } = request
        else {
            return Err(anyhow!("only the pane's own machine registers questions"));
        };
        if !self.current {
            return Ok(None);
        }
        match self
            .registry
            .route(&kind, &conversation, submission, include_permissions)?
        {
            Routed::Reply(reply) => {
                write_msg(&mut client, &reply).context("answer a remote question lookup")?;
                Ok(None)
            },
            Routed::Accepted { token, answer, .. } => {
                self.submitted.insert(token.clone(), client);
                Ok(Some((token, answer)))
            },
        }
    }

    /// The reference under which other processes on this machine reach these questions, or `None`
    /// while they are not known.
    pub(super) fn endpoint(
        &mut self,
        sockets: &Path,
        conn: &Arc<RemoteConn>,
    ) -> Result<Option<String>> {
        if !self.current {
            return Ok(None);
        }
        if self
            .endpoint
            .as_ref()
            .is_none_or(|endpoint| !endpoint.socket.0.exists())
        {
            self.endpoint = Some(Endpoint::bind(sockets, Arc::downgrade(conn))?);
        }
        Ok(self
            .endpoint
            .as_ref()
            .map(|endpoint| endpoint.reference.clone()))
    }
}

/// Beside the ssh sockets, where a socket that a crashed session left is swept up.
pub(crate) fn endpoint_path(sockets: &Path, reference: &str) -> PathBuf {
    super::ssh::local_socket_dir(sockets).join(format!("{reference}.sock"))
}

/// Removes the socket's file. Its thread has one as well, so that no lookup finds a socket that
/// nobody serves.
struct SocketFile(PathBuf);

impl Drop for SocketFile {
    fn drop(&mut self) {
        // Fails only if something has already removed it.
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A listening question socket. Dropping it ends its thread.
struct Endpoint {
    reference: String,
    socket: SocketFile,
    _stop: UnixStream,
}

impl Endpoint {
    fn bind(sockets: &Path, conn: Weak<RemoteConn>) -> Result<Self> {
        let reference = format!("q{}", crate::pty_host::protocol::new_host_id());
        let path = endpoint_path(sockets, &reference);
        ensure_secure_dir(&super::ssh::local_socket_dir(sockets))?;
        crate::pty_host::protocol::check_socket_path_length(&path, 0)?;
        let listener = UnixListener::bind(&path)
            .with_context(|| format!("failed to bind {}", path.display()))?;
        let served = SocketFile(path.clone());
        let socket = SocketFile(path);
        let (stop, stopped) = UnixStream::pair().context("watch a question endpoint")?;
        stopped
            .set_read_timeout(Some(RETRY_WAIT))
            .context("bound the wait of a question endpoint")?;
        crate::pty_host::secure_socket(&socket.0, 0o1700)?;
        std::thread::Builder::new()
            .name("remote-questions".to_owned())
            .spawn(move || {
                let _served = served;
                serve(
                    &stopped,
                    || next_client(&listener, &stopped),
                    |client| answer_client(client, &conn),
                );
            })
            .context("failed to start a question endpoint")?;
        Ok(Self {
            reference,
            socket,
            _stop: stop,
        })
    }
}

/// Serve until the endpoint is dropped, `answer` returns false or `next` fails for good.
fn serve(
    stopped: &UnixStream,
    mut next: impl FnMut() -> io::Result<Option<UnixStream>>,
    mut answer: impl FnMut(UnixStream) -> bool,
) {
    let mut failing = false;
    loop {
        match next() {
            Ok(Some(client)) => {
                failing = false;
                if !answer(client) {
                    return;
                }
            },
            Ok(None) => return,
            Err(error) if can_pass(&error) => {
                if !failing {
                    log::warn!("a question endpoint failed and tries again: {error}");
                }
                failing = true;
                if dropped_during_wait(stopped) {
                    return;
                }
            },
            Err(error) => {
                log::warn!("a question endpoint failed: {error}");
                return;
            },
        }
    }
}

/// The next connection, or `None` once the endpoint has been dropped.
fn next_client(listener: &UnixListener, stopped: &UnixStream) -> io::Result<Option<UnixStream>> {
    let mut ready = [
        PollFd::new(stopped.as_fd(), PollFlags::POLLIN),
        PollFd::new(listener.as_fd(), PollFlags::POLLIN),
    ];
    poll(&mut ready, PollTimeout::NONE)?;
    if ready[0].any().unwrap_or(true) {
        return Ok(None);
    }
    listener.accept().map(|(client, _)| Some(client))
}

fn can_pass(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| {
        matches!(
            Errno::from_raw(code),
            Errno::EINTR
                | Errno::EAGAIN
                | Errno::ECONNABORTED
                | Errno::EPROTO
                | Errno::EMFILE
                | Errno::ENFILE
                | Errno::ENOBUFS
                | Errno::ENOMEM
        )
    })
}

/// Wait for the read timeout of `stopped`. This does not use `poll`, which can be what fails.
fn dropped_during_wait(mut stopped: &UnixStream) -> bool {
    !stopped.read_exact(&mut [0]).is_err_and(|error| {
        matches!(
            error.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        )
    })
}

/// Returns false once the pane's connection is gone.
fn answer_client(client: UnixStream, conn: &Weak<RemoteConn>) -> bool {
    let Some(conn) = conn.upgrade() else {
        return false;
    };
    handle(client, &conn)
        .context("answer a remote question request")
        .non_fatal();
    true
}

fn handle(mut client: UnixStream, conn: &RemoteConn) -> Result<()> {
    client
        .set_read_timeout(Some(REQUEST_TIMEOUT))
        .context("bound a question request")?;
    client
        .set_write_timeout(Some(REQUEST_TIMEOUT))
        .context("bound a question reply")?;
    match read_msg(&mut client)? {
        Some(ServerToHostMsg::Question(request)) => {
            let accepted = conn.questions().request(request, client)?;
            match accepted {
                Some((token, answer)) => conn.answer_question(token, answer),
                None => Ok(()),
            }
        },
        Some(_) => Err(anyhow!("expected a question request")),
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "../../unit/pty_host_remote_questions_tests.rs"]
mod pty_host_remote_questions_tests;
