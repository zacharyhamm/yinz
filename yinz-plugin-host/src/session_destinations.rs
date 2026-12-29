//! Requests always travel to the acting client, never to the plugin's map owner.
use crate::{plugin_map::PluginEnv, yinz_exports::session_list_snapshot};
use anyhow::ensure;
use std::sync::mpsc;
use yinz_bus::server_instruction::ServerInstruction;
use yinz_plugin_protocol::TypedReply;
use yinz_runtime::errors::prelude::*;
use yinz_types::{data::ClientId, session_destination::*};

fn scoped_id(env: &PluginEnv, id: &str) -> Result<String> {
    ensure!(
        !id.is_empty() && id.len() <= 128,
        "Invalid session request ID"
    );
    Ok(format!(
        "{}:{}:{id}",
        env.plugin_id,
        env.generation.unwrap_or_default()
    ))
}

fn enqueue(
    env: &PluginEnv,
    client: ClientId,
    request: ClientRequest,
) -> Result<mpsc::Receiver<Result<ClientReply, String>>> {
    let (reply, receiver) = mpsc::channel();
    env.senders
        .send_to_server(ServerInstruction::SessionRequest {
            client,
            request: Request {
                token: uuid::Uuid::new_v4().to_string(),
                request,
            },
            reply,
        })
        .context("request client session operation")?;
    Ok(receiver)
}

fn request(env: &mut PluginEnv, request: ClientRequest) -> Result<ClientReply> {
    let new_preparation = if let ClientRequest::Switch(
        SwitchRequest::Prepare { id, .. } | SwitchRequest::NewRemote { id, .. },
    ) = &request
    {
        let key = (env.client_id, id.clone());
        env.session_preparations.insert(key.clone()).then_some(key)
    } else {
        None
    };
    let completion = match &request {
        ClientRequest::Switch(SwitchRequest::Commit(id) | SwitchRequest::Cancel(id)) => {
            Some((env.client_id, id.clone()))
        },
        _ => None,
    };
    let response = enqueue(env, env.client_id, request)
        .inspect_err(|_| {
            if let Some(key) = &new_preparation {
                env.session_preparations.remove(key);
            }
        })?
        .recv_timeout(std::time::Duration::from_secs(3))
        .context("client did not answer session request")?;
    // A missing reply leaves ownership uncertain; only confirmed replies release it.
    if response.is_err()
        && let Some(key) = new_preparation
    {
        env.session_preparations.remove(&key);
    }
    if matches!(response, Ok(ClientReply::Complete))
        && let Some(key) = completion
    {
        env.session_preparations.remove(&key);
    }
    let mut reply = response.map_err(anyhow::Error::msg)?;
    // Older external v1 readers reject unknown inventory fields, even in tagged replies.
    if !env.builtin_sdk
        && let ClientReply::Inventory(inventory) = &mut reply
    {
        inventory.bookmarks.clear();
        inventory.supports_remote_session_listing = false;
        inventory.supports_reserved_local_bookmark = false;
    }
    Ok(reply)
}

pub(crate) fn cancel_preparations(env: &mut PluginEnv) {
    for (client, id) in std::mem::take(&mut env.session_preparations) {
        enqueue(
            env,
            client,
            ClientRequest::Switch(SwitchRequest::Cancel(id)),
        )
        .context("cancel disposed plugin's session preparation")
        .non_fatal();
    }
}

/// The server refused the request because the acting client cannot receive it.
fn is_unsupported_client(error: &anyhow::Error) -> bool {
    error.to_string() == UNSUPPORTED_CLIENT
}

pub(crate) fn inventory(env: &mut PluginEnv, id: String) -> Result<TypedReply> {
    let snapshot = session_list_snapshot(env)?;
    let id = scoped_id(env, &id)?;
    let inventory = merge(snapshot, client_inventory(env, id)?);
    Ok(TypedReply::Inventory(inventory))
}

fn client_inventory(env: &mut PluginEnv, id: String) -> Result<Inventory> {
    match request(env, ClientRequest::Inventory(id)) {
        Ok(ClientReply::Inventory(inventory)) => Ok(inventory),
        Ok(_) => bail!("Client returned an invalid session inventory"),
        // An older client can still switch between this server's sessions the server's way.
        Err(error) if is_unsupported_client(&error) => Ok(Inventory {
            current_machine: Destination::CurrentServer,
            entries: Vec::new(),
            bookmarks: Vec::new(),
            current_server_only: true,
            supports_remote_session_listing: false,
            supports_reserved_local_bookmark: false,
        }),
        Err(error) => Err(error),
    }
}

fn merge(snapshot: yinz_types::data::SessionListSnapshot, mut inventory: Inventory) -> Inventory {
    // The server has authoritative metadata and saved sessions for its own machine.
    inventory
        .entries
        .retain(|entry| entry.destination != inventory.current_machine);
    for (name, _) in snapshot.resurrectable_sessions {
        if !snapshot.live_sessions.iter().any(|live| live.name == name) {
            inventory.entries.push(Entry {
                destination: Destination::CurrentServer,
                name: Some(name.into_string()),
                status: "Saved".into(),
                current: false,
                saved: true,
            });
        }
    }
    for session in snapshot.live_sessions {
        inventory.entries.push(Entry {
            destination: Destination::CurrentServer,
            name: Some(session.name.into_string()),
            status: if session.is_current_session {
                "Current session"
            } else {
                "Running"
            }
            .into(),
            current: session.is_current_session,
            saved: false,
        });
    }
    inventory
}

pub(crate) fn switch(env: &mut PluginEnv, mut operation: SwitchRequest) -> Result<TypedReply> {
    ensure!(
        !operation.requires_session_management() || env.builtin_sdk,
        "Only bundled plugins can create remote sessions or manage bookmarks"
    );
    let id = match &mut operation {
        SwitchRequest::ListRemote { id, host } => {
            ensure!(
                env.builtin_sdk,
                "Only bundled plugins can list remote sessions"
            );
            ensure!(!host.trim().is_empty(), "Missing SSH host");
            let original = std::mem::replace(id, scoped_id(env, id)?);
            let mut reply = request(env, ClientRequest::Switch(operation))?;
            // The server checked the scoped ID. Return the caller's original ID.
            let ClientReply::RemoteSessions { id, .. } = &mut reply else {
                bail!("Invalid remote session listing")
            };
            *id = original;
            return Ok(TypedReply::SessionSwitch(reply));
        },
        SwitchRequest::Prepare { id, target } => {
            if target.saved {
                ensure!(
                    target.destination == Destination::CurrentServer,
                    "Only current-server saved sessions can be resurrected"
                );
                let snapshot = session_list_snapshot(env)?;
                ensure!(
                    snapshot
                        .resurrectable_sessions
                        .iter()
                        .any(|(name, _)| name.as_str() == target.name),
                    "Saved session no longer exists"
                );
            }
            id
        },
        SwitchRequest::ListBookmarks
        | SwitchRequest::RemoveBookmark(_)
        | SwitchRequest::ManageBookmarks { .. }
        | SwitchRequest::AssignBookmark { .. }
        | SwitchRequest::MoveBookmark { .. } => {
            return request(env, ClientRequest::Switch(operation)).map(TypedReply::SessionSwitch);
        },
        SwitchRequest::NewRemote { id, .. }
        | SwitchRequest::Status(id)
        | SwitchRequest::Commit(id)
        | SwitchRequest::Cancel(id) => id,
    };
    *id = scoped_id(env, id)?;
    let cancel = matches!(operation, SwitchRequest::Cancel(_));
    let reply = match request(env, ClientRequest::Switch(operation)) {
        // A client that cannot prepare a switch has none to cancel.
        Err(error) if cancel && is_unsupported_client(&error) => ClientReply::Complete,
        reply => reply?,
    };
    Ok(TypedReply::SessionSwitch(reply))
}

#[cfg(test)]
#[path = "unit/session_destinations.rs"]
mod tests;
