//! Per-client key layers that plugins set with `PluginCommand::SetInputLayer`.
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use yinz_runtime::{channels::Sender, errors::prelude::*};
use yinz_types::data::{InputLayer, InputMode};
use yinz_types::input::{actions::Action, keybinds::Keybinds};
use yinz_types::keys::{BareKey, KeyWithModifier};

use crate::{is_attached, with_session_mut, ClientId, SessionMetaData, SessionState};

/// Each client's layers, oldest first, with the generation of the plugin instance that owns
/// each one. A client without layers has no entry.
#[derive(Debug, Default)]
pub(crate) struct InputLayers(HashMap<ClientId, Vec<(u64, InputLayer)>>);

impl InputLayers {
    /// Replaces the owner's layer in place, or puts a new one on top.
    fn set(&mut self, client_id: ClientId, generation: u64, layer: InputLayer) {
        let layers = self.0.entry(client_id).or_default();
        match layers.iter_mut().find(|(owner, _)| *owner == generation) {
            Some((_, existing)) => *existing = layer,
            None => layers.push((generation, layer)),
        }
    }

    /// Removes the owner's layer for one client, or for all of them.
    fn remove(&mut self, client_id: Option<ClientId>, generation: u64) {
        self.0.retain(|client, layers| {
            if client_id.is_none_or(|removed| removed == *client) {
                layers.retain(|(owner, _)| *owner != generation);
            }
            !layers.is_empty()
        });
    }

    pub(crate) fn forget_client(&mut self, client_id: ClientId) {
        self.0.remove(&client_id);
    }

    /// The actions the client's layers give `key`. `None` leaves the key to the ordinary
    /// keybinding lookup.
    pub(crate) fn actions_for_key(
        &self,
        client_id: ClientId,
        keybinds: &Keybinds,
        mode: &InputMode,
        key: &KeyWithModifier,
        raw_bytes: &[u8],
    ) -> Option<Vec<Action>> {
        let layers = self.0.get(&client_id)?;
        if *mode != InputMode::Normal || is_bound(keybinds, key, raw_bytes) {
            return None;
        }
        for (_, layer) in layers.iter().rev() {
            if let Some(binding) = layer
                .bindings
                .iter()
                .find(|binding| matches!(binding.keys.as_slice(), [bound] if bound == key))
            {
                return Some(binding.actions.clone());
            }
            if layer.swallow_unmatched {
                return Some(vec![Action::NoOp]);
            }
        }
        None
    }
}

/// Whether the client's keybindings bind the key in Normal mode, even to nothing.
///
/// The keybinding lookup treats a raw LF as Ctrl+J, whatever `key` says, and honours an empty
/// Ctrl+J binding, for which the router reports Enter.
fn is_bound(keybinds: &Keybinds, key: &KeyWithModifier, raw_bytes: &[u8]) -> bool {
    let bound = |key: &KeyWithModifier| {
        keybinds
            .get_actions_for_key_in_mode(&InputMode::Normal, key)
            .is_some()
    };
    bound(key)
        || (raw_bytes == [10]
            && bound(&KeyWithModifier::new(BareKey::Char('j')).with_ctrl_modifier()))
}

/// `ServerInstruction::SetInputLayer`. Answers after the change is made and the session lock is
/// released, so the next key the router reads finds it.
pub(crate) fn set_input_layer(
    generation: u64,
    client_id: Option<ClientId>,
    layer: Option<InputLayer>,
    reply: Option<Sender<Result<(), String>>>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) {
    let outcome = change_input_layer(generation, client_id, layer, session_state, session_data);
    if let Some(reply) = reply {
        let _ = reply.send(outcome.map_err(|error| format!("{error:#}")));
    } else {
        outcome.context("changing a key layer").non_fatal();
    }
}

/// Only an attached client has layers.
fn change_input_layer(
    generation: u64,
    client_id: Option<ClientId>,
    layer: Option<InputLayer>,
    session_state: &Arc<RwLock<SessionState>>,
    session_data: &Arc<RwLock<Option<SessionMetaData>>>,
) -> Result<()> {
    if let Some(client_id) = client_id
        && !is_attached(client_id, session_state)?
    {
        bail!("client {client_id} is not attached");
    }
    if client_id.is_none() && layer.is_some() {
        bail!("a key layer needs a client");
    }
    with_session_mut(session_data, |session| match (client_id, layer) {
        (Some(client_id), Some(layer)) => session.input_layers.set(client_id, generation, layer),
        (client_id, _) => session.input_layers.remove(client_id, generation),
    })?
    .context("the session is not running")
}

#[cfg(test)]
#[path = "unit/input_layer_tests.rs"]
mod tests;
