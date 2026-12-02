//! The connection that received a native request is the only connection that answers it.
use super::*;
use tokio::{
    net::UnixStream,
    task::{AbortHandle, JoinSet},
};
use yinz_process::questions::{parse, Pending};

struct Request {
    thread: String,
    turn: String,
    task: AbortHandle,
}

#[derive(Default)]
pub(super) struct Questions {
    tasks: JoinSet<Result<(Value, Value, UnixStream)>>,
    open: HashMap<Value, Request>,
    // A queued TUI reply may arrive after web submission or provider cancellation.
    outstanding: HashSet<Value>,
}

impl Questions {
    pub(super) fn observe(&mut self, msg: &Value, registration: &Registration) {
        let params = &msg["params"];
        let selected = registration.conversations.borrow().selected.clone();
        if msg["method"] == "serverRequest/resolved" {
            self.outstanding.remove(&params["requestId"]);
        }
        self.open.retain(|id, request| {
            let Request {
                thread, turn, task, ..
            } = request;
            let ended = msg["method"] == "turn/completed"
                && params["threadId"] == thread.as_str()
                && params["turn"]["id"] == turn.as_str();
            let closed = msg["method"] == "thread/closed" && params["threadId"] == thread.as_str();
            let resolved = msg["method"] == "serverRequest/resolved"
                && params["threadId"] == thread.as_str()
                && params["requestId"] == *id;
            if selected.as_ref() != Some(thread) || ended || resolved || closed {
                task.abort();
                // Selection changes only retire web controls. The daemon still owns the native request.
                if ended || resolved || closed {
                    self.outstanding.remove(id);
                }
                false
            } else {
                true
            }
        });
        if msg["method"].is_null() || msg["id"].is_null() {
            return;
        }
        let id = msg["id"].clone();
        self.outstanding.insert(id.clone());
        if let Some(old) = self.open.remove(&id) {
            old.task.abort();
        }
        if msg["method"] != "item/tool/requestUserInput" {
            return;
        }
        let Some(thread) = params["threadId"]
            .as_str()
            .filter(|s| Some(*s) == selected.as_deref())
        else {
            return;
        };
        let Some(turn) = params["turnId"].as_str() else {
            return;
        };
        let Some(reference) = registration.registry.env.get("YINZ_PANE_REF") else {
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
        let sockets = registration.socket_dir.clone();
        let reference = reference.clone();
        let conversation = thread.to_owned();
        // Fence completions even when a replacement uses the same JSON-RPC id.
        let task_id = id.clone();
        let task = self.tasks.spawn(async move {
            let listener = tokio::task::spawn_blocking(move || {
                Pending::open(&sockets, &reference, "codex", &conversation, group)
            })
            .await
            .context("join Codex question registration")??;
            let (answer, client) = listener.wait().await?;
            Ok((task_id, answer, client))
        });
        self.open.insert(
            id,
            Request {
                thread: thread.into(),
                turn: turn.into(),
                task,
            },
        );
    }

    pub(super) fn selected(&mut self, selected: Option<&str>) {
        self.open.retain(|_, request| {
            if selected == Some(&request.thread) {
                true
            } else {
                request.task.abort();
                false
            }
        });
    }

    pub(super) fn discard_native_reply(&mut self, msg: &Value) -> bool {
        if !msg["method"].is_null() || msg["id"].is_null() {
            return false;
        }
        let id = msg["id"].clone();
        if let Some(request) = self.open.remove(&id) {
            request.task.abort();
        }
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
                    .open
                    .get(&id)
                    .is_some_and(|entry| entry.task.id() == generation)
            {
                self.open.remove(&id);
                self.outstanding.remove(&id);
                return (
                    serde_json::json!({"id":id,"result":{"answers":answers}}),
                    client,
                );
            }
        }
    }
}
