//! The connection that received a native request is the only connection that answers it.
use super::*;
use tokio::{
    net::UnixStream,
    task::{AbortHandle, JoinSet},
};
use yinz_process::questions::{parse, Pending, Question};

struct Request {
    thread: String,
    turn: String,
    group: Vec<Question>,
    task: Option<AbortHandle>,
}

impl Drop for Request {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[derive(Default)]
pub(super) struct Questions {
    tasks: JoinSet<Result<(Value, Value, UnixStream)>>,
    requests: HashMap<Value, Request>,
    // A queued TUI reply may arrive after web submission or provider cancellation.
    outstanding: HashSet<Value>,
}

impl Questions {
    pub(super) fn observe(&mut self, msg: &Value, registration: &Registration) {
        let params = &msg["params"];
        if msg["method"] == "serverRequest/resolved" {
            self.outstanding.remove(&params["requestId"]);
            self.requests.remove(&params["requestId"]);
        }
        self.requests.retain(|id, request| {
            let Request { thread, turn, .. } = request;
            let ended = msg["method"] == "turn/completed"
                && params["threadId"] == thread.as_str()
                && params["turn"]["id"] == turn.as_str();
            let closed = msg["method"] == "thread/closed" && params["threadId"] == thread.as_str();
            if ended || closed {
                self.outstanding.remove(id);
                false
            } else {
                true
            }
        });
        if !msg["method"].is_null() && !msg["id"].is_null() {
            let id = msg["id"].clone();
            self.outstanding.insert(id.clone());
            self.requests.remove(&id);
            if msg["method"] == "item/tool/requestUserInput" {
                self.remember(id, params, registration);
            }
        }
        self.selected(registration);
    }

    fn remember(&mut self, id: Value, params: &Value, registration: &Registration) {
        let Some(thread) = params["threadId"].as_str() else {
            return;
        };
        let Some(turn) = params["turnId"].as_str() else {
            return;
        };
        if registration
            .registry
            .env
            .get("YINZ_REMOTE_PANE_TOKEN")
            .is_some_and(|s| !s.is_empty())
        {
            return;
        }
        let Some(group) = parse("codex", &params["questions"]) else {
            return;
        };
        self.requests.insert(
            id,
            Request {
                thread: thread.into(),
                turn: turn.into(),
                group,
                task: None,
            },
        );
    }

    pub(super) fn selected(&mut self, registration: &Registration) {
        let conversations = registration.conversations.borrow();
        let Some(reference) = registration.registry.env.get("YINZ_PANE_REF") else {
            return;
        };
        for (id, request) in &mut self.requests {
            if conversations.selected.as_ref() != Some(&request.thread) {
                if let Some(task) = request.task.take() {
                    task.abort();
                }
                continue;
            }
            if request.task.is_some() {
                continue;
            }
            let sockets = registration.socket_dir.clone();
            let reference = reference.clone();
            let conversation = request.thread.clone();
            let group = request.group.clone();
            let id = id.clone();
            request.task = Some(self.tasks.spawn(async move {
                let listener = tokio::task::spawn_blocking(move || {
                    Pending::open(&sockets, &reference, "codex", &conversation, group)
                })
                .await
                .context("join Codex question registration")??;
                let (answer, client) = listener.wait().await?;
                Ok((id, answer, client))
            }));
        }
    }

    pub(super) fn discard_native_reply(&mut self, msg: &Value) -> bool {
        if !msg["method"].is_null() || msg["id"].is_null() {
            return false;
        }
        let id = msg["id"].clone();
        self.requests.remove(&id);
        !self.outstanding.remove(&id)
    }

    pub(super) async fn next(&mut self) -> (Value, UnixStream) {
        loop {
            if self.tasks.is_empty() {
                std::future::pending::<()>().await;
            }
            if let Some(Ok((generation, Ok((id, answers, client))))) =
                self.tasks.join_next_with_id().await
                && self
                    .requests
                    .get(&id)
                    .and_then(|entry| entry.task.as_ref())
                    .is_some_and(|task| task.id() == generation)
            {
                self.requests.remove(&id);
                self.outstanding.remove(&id);
                return (
                    serde_json::json!({"id":id,"result":{"answers":answers}}),
                    client,
                );
            }
        }
    }
}
