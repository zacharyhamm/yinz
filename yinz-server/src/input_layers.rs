//! Per-client key layers that plugins set with `PluginCommand::SetInputLayer`.
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use yinz_bus::screen::AppKeysStep;
use yinz_runtime::{channels::Sender, errors::prelude::*};
use yinz_types::data::{InputLayer, InputMode};
use yinz_types::input::{actions::Action, keybinds::Keybinds};
use yinz_types::keys::{BareKey, KeyWithModifier};
use yinz_types::structured_render::{KeySet, OtherKeys};

use crate::{is_attached, with_session_mut, ClientId, SessionMetaData, SessionState};

#[derive(Debug, Default)]
pub(crate) struct InputLayers(
    /// Each client's layers, oldest first, with the generation of the plugin instance that owns
    /// each one. A client without layers has no entry.
    HashMap<ClientId, Vec<(u64, InputLayer)>>,
    /// The keys of the sequence each client is in the middle of. Only a client with layers has an
    /// entry, and never an empty one.
    HashMap<ClientId, Vec<KeyWithModifier>>,
);

/// What the layers make of one key.
#[derive(Debug, Default)]
pub(crate) struct LayerResolution {
    /// `None` leaves the key to the ordinary keybinding lookup.
    pub(crate) actions: Option<Vec<Action>>,
    /// The keys to hold from now on, if they change. For
    /// [`SessionMetaData::hold_layer_keys`], once no overlay has taken the key.
    pub(crate) held: Option<Vec<KeyWithModifier>>,
}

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
        self.1.retain(|client, _| self.0.contains_key(client));
    }

    pub(crate) fn forget_client(&mut self, client_id: ClientId) {
        self.0.remove(&client_id);
        self.end_sequence(client_id);
    }

    pub(crate) fn end_sequence(&mut self, client_id: ClientId) {
        self.1.remove(&client_id);
    }

    /// The resolution of a key that is handled without layers: it ends any sequence.
    pub(crate) fn bypassed(&self, client_id: ClientId) -> LayerResolution {
        LayerResolution {
            actions: None,
            held: self.1.contains_key(&client_id).then(Vec::new),
        }
    }

    /// Matches the client's held keys and `key` against its layers. Changes nothing, because an
    /// overlay may yet take the key.
    fn resolve_key(
        &self,
        client_id: ClientId,
        keybinds: &Keybinds,
        mode: &InputMode,
        key: &KeyWithModifier,
        raw_bytes: &[u8],
    ) -> LayerResolution {
        let Some(layers) = self.0.get(&client_id) else {
            return LayerResolution::default();
        };
        if *mode != InputMode::Normal {
            return self.bypassed(client_id);
        }
        let held = self.1.get(&client_id);
        // After a prefix the key belongs to the sequence, even if the user has bound it.
        if held.is_none() && is_bound(keybinds, key, raw_bytes) {
            return LayerResolution::default();
        }
        let mut pressed = held.cloned().unwrap_or_default();
        pressed.push(key.clone());
        // Running a binding or dropping a key ends the sequence.
        let finish = |actions| LayerResolution {
            actions: Some(actions),
            held: held.is_some().then(Vec::new),
        };
        for (_, layer) in layers.iter().rev() {
            if let Some(binding) = layer
                .bindings
                .iter()
                .find(|binding| binding.keys.starts_with(&pressed))
            {
                if binding.keys.len() == pressed.len() {
                    return finish(binding.actions.clone());
                }
                return LayerResolution {
                    actions: Some(vec![Action::NoOp]),
                    held: Some(pressed),
                };
            }
            if layer.swallow_unmatched {
                return finish(vec![Action::NoOp]);
            }
        }
        if held.is_some() {
            return finish(vec![Action::NoOp]);
        }
        LayerResolution::default()
    }
}

/// Whether the action can change neither the client's mode nor what has the focus. A window can
/// go on with other input right after such a key. An action that is not known to be one counts as
/// one that can.
fn is_steady(action: &Action, mode: InputMode) -> bool {
    use Action::*;
    match action {
        NoOp
        | Resize { .. }
        | ResizeByPaneId { .. }
        | MovePane { .. }
        | MovePaneBackwards
        | MoveTab { .. }
        | Copy
        | DumpScreen { .. }
        | DumpLayout
        | SaveSession
        | TogglePaneFrames
        | SetPaneFrameStyle(_)
        | ToggleActiveSyncTab
        | SetPaneColor { .. }
        | SetDarkTheme
        | SetLightTheme
        | ToggleTheme
        | PaneNameInput { .. }
        | TabNameInput { .. }
        | SearchInput { .. } => true,
        // In any other mode a pane that is scrolled up puts the client in Scroll mode. Scrolling
        // down can leave it, also to show what is typed.
        ScrollUp | PageScrollUp | HalfPageScrollUp | ScrollToTop => mode == InputMode::Scroll,
        Write { .. } | WriteChars { .. } | WriteToPaneId { .. } | WriteCharsToPaneId { .. } => {
            mode != InputMode::Scroll
        },
        _ => false,
    }
}

// Only expose keys for actions that can change focus, geometry or key routing.
// In particular, don't export unrelated bindings such as WriteChars or Copy.
fn redirects_navigation(action: &Action) -> bool {
    use Action::*;
    match action {
        SkipConfirm { action } => redirects_navigation(action),
        SwitchToMode { .. }
        | SwitchModeForAllClients { .. }
        | Confirm
        | Deny
        | Reconfigure { .. }
        | ToggleCommandPalette
        | FocusNextPane
        | FocusPreviousPane
        | FocusLastPane
        | FocusPaneTabs
        | PreviousPaneTab
        | NextPaneTab
        | SwitchFocus
        | MoveFocus { .. }
        | MoveFocusOrTab { .. }
        | MovePane { .. }
        | MovePaneBackwards
        | Resize { .. }
        | ToggleFocusFullscreen
        | ToggleFocusNoUiFullscreen
        | TogglePaneFrames
        | TogglePaneEmbedOrFloating
        | ToggleFloatingPanes
        | ShowFloatingPanes { .. }
        | HideFloatingPanes { .. }
        | CloseFocus
        | CloseFocusByPaneId { .. }
        | ClosePaneByRef { .. }
        | CloseTerminalPane { .. }
        | ClosePluginPane { .. }
        | StackPanes { .. }
        | TogglePanePinned
        | TogglePanePinnedByPaneId { .. }
        | TogglePaneEmbedOrFloatingByPaneId { .. }
        | ToggleFloatingPanesByTabId { .. }
        | MovePaneByPaneId { .. }
        | MovePaneBackwardsByPaneId { .. }
        | ResizeByPaneId { .. }
        | ChangeFloatingPaneCoordinates { .. }
        | ToggleFocusFullscreenByPaneId { .. }
        | ToggleFocusNoUiFullscreenByPaneId { .. }
        | EditScrollbackByPaneId { .. }
        | NewPane { .. }
        | NewBlockingPane { .. }
        | NewFloatingPane { .. }
        | NewTiledPane { .. }
        | NewInPlacePane { .. }
        | NewStackedPane { .. }
        | EditFile { .. }
        | EditScrollback { .. }
        | Run { .. }
        | NewTab { .. }
        | CloseTab
        | CloseTabById { .. }
        | WarpPane { .. }
        | WarpTab { .. }
        | WarpTabFrom { .. }
        | AdoptPane { .. }
        | AdoptTab { .. }
        | StartOrReloadPlugin { .. }
        | GoToNextTab
        | GoToPreviousTab
        | GoToTab { .. }
        | GoToTabName { .. }
        | GoToTabById { .. }
        | ToggleTab
        | MoveTab { .. }
        | NewTabGroup
        | NewNamedTabGroup { .. }
        | GoToTabGroupName { .. }
        | CloseCurrentTabGroup
        | GoToNextTabGroup
        | GoToPreviousTabGroup
        | MovePaneToNextTabGroup
        | MovePaneToPreviousTabGroup
        | GoToTabInGroup { .. }
        | SwitchTabGroup { .. }
        | CloseTabGroup { .. }
        | SwitchSession { .. }
        | LaunchOrFocusPlugin { .. }
        | LaunchPlugin { .. }
        | OpenSessions
        | RunMacro { .. }
        | OpenAgents
        | NewTiledPluginPane { .. }
        | NewFloatingPluginPane { .. }
        | NewInPlacePluginPane { .. }
        | FocusTerminalPaneWithId { .. }
        | FocusPluginPaneWithId { .. }
        | FocusPaneByPaneId { .. }
        | BreakPane
        | BreakPaneLeft
        | BreakPaneRight
        | FocusHostSession
        | FocusGuestSession
        | ToggleHostFullscreen
        | ActivateNotification
        | ActivateLastNotification
        | ReturnFromNotification
        | PreviousSwapLayoutByTabId { .. }
        | NextSwapLayoutByTabId { .. }
        | PreviousSwapLayout
        | NextSwapLayout
        | OverrideLayout { .. } => true,
        _ => false,
    }
}

impl SessionMetaData {
    fn navigation_shortcuts(&self, client: ClientId) -> yinz_types::structured_render::Shortcuts {
        use yinz_types::structured_render::NavigationAction as Nav;
        let Some((bindings, mode, _)) = self.get_client_keybinds_and_mode(&client) else {
            return Default::default();
        };
        if self.locked_escapes.contains_key(&client)
            || self.key_passthrough_clients.contains_key(&client)
            || self.command_palette_restore_modes.contains_key(&client)
        {
            return Default::default();
        }
        // Include possible continuations, but use the router's lookup to decide priority,
        // including held sequences, swallowed keys and explicit empty bindings.
        let candidates = bindings
            .0
            .get(mode)
            .into_iter()
            .flat_map(|map| map.keys())
            .chain(
                self.input_layers
                    .0
                    .get(&client)
                    .into_iter()
                    .flatten()
                    .flat_map(|(_, layer)| &layer.bindings)
                    .flat_map(|binding| &binding.keys),
            )
            .collect::<std::collections::BTreeSet<_>>();
        let mut shortcuts = yinz_types::structured_render::Shortcuts {
            held_prefix: self.input_layers.1.contains_key(&client),
            ..Default::default()
        };
        for key in candidates {
            let layer = self.resolve_layer_key(client, bindings, mode, key, &[]);
            let Some(actions) = layer
                .actions
                .as_ref()
                .or_else(|| bindings.get_actions_for_key_in_mode(mode, key))
            else {
                continue;
            };
            let action = match actions.as_slice() {
                [Action::GoToNextTab] => Nav::NextTab,
                [Action::GoToPreviousTab] => Nav::PreviousTab,
                [Action::MoveFocus { direction }] => Nav::Focus(*direction),
                _ => {
                    // A prefix changes how the next key is routed. An empty
                    // held list just ends the sequence, even for swallowed keys.
                    if layer.held.is_some_and(|keys| !keys.is_empty())
                        || actions.iter().any(redirects_navigation)
                    {
                        shortcuts.redirects.push(key.clone());
                    }
                    continue;
                },
            };
            shortcuts.direct.push((key.clone(), action));
        }
        shortcuts
    }

    /// The keys that Yinz takes from this client, by the router's own lookup. None while another
    /// session gets all of them.
    fn app_keys(&self, client: ClientId) -> Option<KeySet> {
        let (bindings, mode, default_mode) = self.get_client_keybinds_and_mode(&client)?;
        if self.key_passthrough_clients.contains_key(&client) {
            return None;
        }
        // The screen drops text in these modes, or types it into a name or a search.
        let text = !matches!(mode, InputMode::Normal | InputMode::Locked);
        if self.locked_escapes.contains_key(&client) {
            return Some(KeySet {
                pair: true,
                text,
                ..KeySet::default()
            });
        }
        let layers = (*mode == InputMode::Normal
            && !self.command_palette_restore_modes.contains_key(&client))
        .then(|| self.input_layers.0.get(&client))
        .flatten();
        let holds_sequence = layers.is_some() && self.input_layers.1.contains_key(&client);
        let swallows = layers
            .into_iter()
            .flatten()
            .any(|(_, layer)| layer.swallow_unmatched);
        // See `Keybinds::default_action_for_mode`.
        let others = match *mode {
            _ if holds_sequence || swallows => OtherKeys::Yinz,
            mode if mode == InputMode::Locked || mode == default_mode => OtherKeys::Pane,
            InputMode::RenameTab | InputMode::RenamePane | InputMode::EnterSearch => {
                OtherKeys::Text
            },
            _ => OtherKeys::Yinz,
        };
        let mut keys = KeySet {
            others,
            text,
            ..KeySet::default()
        };
        // Any key goes on with the sequence or ends it.
        if holds_sequence {
            return Some(keys);
        }
        let bound = bindings.0.get(mode).into_iter().flat_map(|map| map.keys());
        let layered = layers
            .into_iter()
            .flatten()
            .flat_map(|(_, layer)| &layer.bindings)
            .filter_map(|binding| binding.keys.first());
        for key in bound.chain(layered) {
            let layer = self.resolve_layer_key(client, bindings, mode, key, &[]);
            let Some(actions) = layer
                .actions
                .as_ref()
                .or_else(|| bindings.get_actions_for_key_in_mode(mode, key))
            else {
                continue;
            };
            let starts_sequence = layer.held.is_some_and(|keys| !keys.is_empty());
            let steady = !starts_sequence && actions.iter().all(|action| is_steady(action, *mode));
            let set = if steady {
                &mut keys.steady
            } else {
                &mut keys.moving
            };
            set.insert(key.clone());
        }
        let backspace = KeyWithModifier::new(BareKey::Backspace);
        if others == OtherKeys::Text && !keys.moving.contains(&backspace) {
            keys.steady.insert(backspace);
        }
        Some(keys)
    }

    /// Tell the screen which keys the client's window may not give to its app.
    pub(super) fn publish_app_keys(&self, client: ClientId) {
        if self
            .keyboards
            .get(&client)
            .is_some_and(|keyboard| keyboard.app_keys)
        {
            self.senders
                .send_to_screen(crate::screen::ScreenInstruction::AppKeys(
                    client,
                    AppKeysStep::Keys(self.app_keys(client)),
                ))
                .context("publishing the keys that an app does not get")
                .non_fatal();
        }
    }

    /// Call this after every change of the mode, the keybindings or the layers of a client.
    pub(super) fn publish_navigation(&self, client: ClientId) {
        self.publish_app_keys(client);
        if self
            .keyboards
            .get(&client)
            .is_some_and(|keyboard| keyboard.navigation)
        {
            self.senders
                .send_to_screen(crate::screen::ScreenInstruction::NavigationShortcuts(
                    client,
                    self.navigation_shortcuts(client),
                ))
                .context("publishing viewer navigation shortcuts")
                .non_fatal();
        }
    }

    /// What the client's layers make of `key` in its current mode.
    pub(crate) fn resolve_layer_key(
        &self,
        client_id: ClientId,
        keybinds: &Keybinds,
        mode: &InputMode,
        key: &KeyWithModifier,
        raw_bytes: &[u8],
    ) -> LayerResolution {
        // The palette is taking the keys and holds the client in Locked mode. The sequence goes
        // on when it closes.
        if self.command_palette_restore_modes.contains_key(&client_id) {
            return LayerResolution::default();
        }
        self.input_layers
            .resolve_key(client_id, keybinds, mode, key, raw_bytes)
    }

    /// Stores the keys of the client's sequence; none ends it. The session may have changed since
    /// the key was resolved, so keys that could no longer continue a sequence are not kept.
    pub(crate) fn hold_layer_keys(&mut self, client_id: ClientId, keys: Vec<KeyWithModifier>) {
        let in_normal_mode = self.current_input_modes.get(&client_id) == Some(&InputMode::Normal);
        if keys.is_empty()
            || !in_normal_mode
            || self.key_passthrough_clients.contains_key(&client_id)
            || !self.input_layers.0.contains_key(&client_id)
        {
            self.input_layers.end_sequence(client_id);
        } else {
            self.input_layers.1.insert(client_id, keys);
        }
        self.publish_navigation(client_id);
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
    with_session_mut(session_data, |session| {
        match (client_id, layer) {
            (Some(client_id), Some(layer)) => {
                session.input_layers.set(client_id, generation, layer)
            },
            (client_id, _) => session.input_layers.remove(client_id, generation),
        }
        if let Some(client) = client_id {
            session.publish_navigation(client)
        } else {
            for &client in session.keyboards.keys() {
                session.publish_navigation(client);
            }
        }
    })?
    .context("the session is not running")
}

#[cfg(test)]
#[path = "unit/input_layer_tests.rs"]
mod input_layer_tests;
