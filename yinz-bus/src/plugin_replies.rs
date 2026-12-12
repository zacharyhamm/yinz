//! Replies to a plugin runtime's asynchronous operations.
//!
//! An event produced for a plugin generation (one runtime instance) is a reply: it belongs to
//! that runtime, including while its notification waits on the bus or on the runtime's pinned
//! executor. [`ThreadSenders::send_plugin_event`] routes every such event through here, so a
//! runtime in cleanup still receives the replies it is owed and a disposed one never sees them.
//! [`ThreadSenders::send_to_plugin`] refuses a raw `PluginEvent`, which would skip the mailbox.
//!
//! An event with no generation is not a reply: `send_plugin_event` sends it as an ordinary
//! `Update` for the plugin, to whichever runtime is current. Plugin notifications follow the
//! bus's best-effort delivery (see [`crate::delivery`]).

use crate::plugins::{PluginId, PluginInstruction};
use crate::thread_bus::ThreadSenders;
use crate::ClientId;
use std::collections::{BTreeMap, HashMap};
use std::sync::{mpsc, LazyLock, Mutex, MutexGuard};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::Event;

#[cfg(test)]
#[path = "unit/plugin_replies_tests.rs"]
mod tests;

// Generations are process-wide runtime identities. Replies belong to the runtime,
// including while notifications wait on the bus or its pinned executor.
// ponytail: one registry lock per plugin reply; shard if reply traffic contends.
type PluginReply = (ClientId, Event);
#[derive(Default)]
struct ReplyMailbox {
    next_id: u64,
    pending: BTreeMap<u64, PluginReply>,
    cleanup: Option<mpsc::Sender<PluginReply>>,
}
static REPLY_MAILBOXES: LazyLock<Mutex<HashMap<u64, ReplyMailbox>>> =
    LazyLock::new(Default::default);

fn mailboxes() -> MutexGuard<'static, HashMap<u64, ReplyMailbox>> {
    REPLY_MAILBOXES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// An internal notification can claim its reply only on the owning executor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PluginReplyId {
    generation: u64,
    id: u64,
}

impl PluginReplyId {
    pub fn claim(self) -> Option<PluginReply> {
        let mut mailboxes = mailboxes();
        let mailbox = mailboxes.get_mut(&self.generation)?;
        if mailbox.cleanup.is_some() {
            return None;
        }
        mailbox.pending.remove(&self.id)
    }
}

/// The mailbox of one runtime generation, open for as long as this value lives.
pub struct PluginReplies {
    generation: u64,
}

impl PluginReplies {
    pub fn new(generation: u64) -> Self {
        mailboxes().insert(generation, ReplyMailbox::default());
        Self { generation }
    }

    pub fn begin_cleanup(&self) -> mpsc::Receiver<PluginReply> {
        let (sender, receiver) = mpsc::channel();
        let mut mailboxes = mailboxes();
        if let Some(mailbox) = mailboxes.get_mut(&self.generation) {
            for (_, reply) in std::mem::take(&mut mailbox.pending) {
                let _ = sender.send(reply);
            }
            mailbox.cleanup = Some(sender);
        }
        receiver
    }
}

impl Drop for PluginReplies {
    fn drop(&mut self) {
        mailboxes().remove(&self.generation);
    }
}

/// Route an event for the runtime `generation` names: hand it to an owner in cleanup, record it
/// as a pending reply and enqueue its notification, or, when the generation has no mailbox,
/// enqueue it as a plain `PluginEvent`.
pub(crate) fn route(
    senders: &ThreadSenders,
    plugin_id: PluginId,
    client_id: ClientId,
    generation: u64,
    event: Event,
) -> Result<()> {
    let mut mailboxes = mailboxes();
    let Some(mailbox) = mailboxes.get_mut(&generation) else {
        drop(mailboxes);
        return senders.send_plugin_notification(PluginInstruction::PluginEvent(
            plugin_id, client_id, generation, event,
        ));
    };
    if let Some(sender) = &mailbox.cleanup {
        let _ = sender.send((client_id, event));
        return Ok(());
    }
    let id = mailbox.next_id;
    mailbox.next_id = id.checked_add(1).context("plugin reply IDs exhausted")?;
    mailbox.pending.insert(id, (client_id, event.clone()));
    // Enqueue under the registry lock to preserve producer order with cleanup.
    senders.send_plugin_notification(PluginInstruction::PluginReply(
        plugin_id,
        client_id,
        generation,
        event,
        PluginReplyId { generation, id },
    ))
}
