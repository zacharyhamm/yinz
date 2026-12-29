//! Per-attachment right-click snapshots. Only the bound hook gets the request,
//! and only the builtin gets handles. The publisher never sees click data.
use super::*;
use std::collections::HashSet;
use std::sync::Weak;
use yinz_types::data::{
    ContextMenuContext, ContextMenuEntry, ContextMenuItem, EventType, MenuPaneType, PermissionType,
};
use yinz_types::pane_id::PaneId;

const MAX_LABEL_BYTES: usize = 128;
const MAX_PUBLISHER_ENTRIES: usize = 16;
const MAX_MENU_ENTRIES: usize = 128;

type Grants = Arc<Mutex<Option<HashSet<PermissionType>>>>;

pub(super) struct MenuEntry {
    pub(super) client: Option<ClientId>,
    pub(super) staged_by: Option<ClientId>,
    entry: ContextMenuEntry,
    revision: u64,
    unavailable: Arc<AtomicBool>,
    // Builtins have implicit grants. For other plugins read the host's live
    // permission set, which is independent of the guest executor lock.
    grants: Option<Grants>,
}

impl MenuEntry {
    fn visible(&self, client: ClientId) -> bool {
        self.staged_by.is_none()
            && self.client.is_none_or(|only| only == client)
            && !self.unavailable.load(Ordering::Acquire)
            && self.grants.as_ref().is_none_or(|grants| {
                grants
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_some_and(|set| set.contains(&PermissionType::PublishContextMenuEntries))
            })
    }

    fn matches(&self, context: &ContextMenuContext) -> bool {
        let pane = match context.pane_id {
            PaneId::Terminal(_) => MenuPaneType::Terminal,
            PaneId::Plugin(_) => MenuPaneType::Plugin,
        };
        let selected = context
            .selected_text
            .as_ref()
            .is_some_and(|s| !s.is_empty());
        self.entry.pane_type.is_none_or(|kind| kind == pane)
            && self
                .entry
                .has_selection
                .is_none_or(|required| required == selected)
    }
}

pub(super) struct MenuRequest {
    id: ContextMenuRequestId,
    pane: PaneId,
    hook: Owner,
    handles: BTreeMap<String, Action>,
    chosen: Option<(Action, Weak<()>)>,
}

pub(crate) fn is_builtin_menu(config: &yinz_config::plugins::PluginConfig) -> bool {
    matches!(&config.location, yinz_types::input::layout::RunPluginLocation::Yinz(tag) if tag.as_str() == "context-menu")
}

impl PluginEnv {
    pub(crate) fn put_menu_entry(&self, entry: ContextMenuEntry) -> Result<()> {
        validate(&entry.id, MAX_ID_BYTES).context("invalid menu entry ID")?;
        validate(&entry.label, MAX_LABEL_BYTES).context("invalid menu label")?;
        let mut state = self.ui_registry()?.0.lock().unwrap();
        let owner = state.owner(self, self.client_id)?;
        let client = audience_for(&owner, self.client_id, entry.audience)?;
        let key = (owner, entry.id.clone());
        state
            .menus
            .retain(|_, row| !row.unavailable.load(Ordering::Acquire));
        if !state.menus.contains_key(&key) {
            anyhow::ensure!(
                state.menus.len() < MAX_MENU_ENTRIES,
                "session menu entry limit reached"
            );
            anyhow::ensure!(
                state
                    .menus
                    .keys()
                    .filter(|(owner, _)| owner == &key.0)
                    .count()
                    < MAX_PUBLISHER_ENTRIES,
                "plugin menu entry limit reached"
            );
        }
        let staged_by = (!state.viewers.contains_key(&self.client_id)).then_some(self.client_id);
        let revision = state.next_revision()?;
        state.menus.insert(
            key,
            MenuEntry {
                client,
                staged_by,
                entry,
                revision,
                unavailable: self.unavailable.clone(),
                grants: (!self.plugin_config.is_builtin()).then(|| self.permissions.clone()),
            },
        );
        Ok(())
    }

    pub(crate) fn remove_menu_entry(&self, id: &str) -> Result<()> {
        validate(id, MAX_ID_BYTES).context("invalid menu entry ID")?;
        let mut state = self.ui_registry()?.0.lock().unwrap();
        let owner = state.owner(self, self.client_id)?;
        state.menus.remove(&(owner, id.to_owned()));
        Ok(())
    }

    // Called for the directed hook event, including replay after a cold load.
    // Do not lock a publisher instance or call a guest to build this view.
    pub(crate) fn prepare_menu(&self, context: &mut ContextMenuContext) -> Result<()> {
        let mut state = self.ui_registry()?.0.lock().unwrap();
        let client = self.client_id;
        let hook = state.owner(self, client)?;
        let State { viewers, menus, .. } = &mut *state;
        let viewer = viewers.get_mut(&client).context("missing menu viewer")?;
        anyhow::ensure!(
            context.client_id == client
                && viewer
                    .menu
                    .as_ref()
                    .is_none_or(|old| old.id < context.request_id),
            "stale menu request"
        );
        let mut handles = BTreeMap::new();
        if is_builtin_menu(&self.plugin_config) {
            let mut rows: Vec<_> = menus
                .iter()
                .filter(|(_, row)| row.visible(client) && row.matches(context))
                .collect();
            rows.sort_by_key(|(_, row)| std::cmp::Reverse(row.entry.priority));
            let mut seen = HashSet::new();
            let mut duplicates = HashSet::new();
            for (_, row) in &rows {
                if !seen.insert(&row.entry.label) {
                    duplicates.insert(&row.entry.label);
                }
            }
            for ((owner, id), row) in rows {
                let token = uuid::Uuid::new_v4().to_string();
                let mut action = Action::new(owner.clone(), client, id.clone(), row.revision);
                action.menu_request = Some(context.request_id);
                handles.insert(token.clone(), action);
                context.items.push(ContextMenuItem {
                    // The renderer trims the right edge. Put the public plugin
                    // ID first so long, identical labels remain distinguishable.
                    label: if duplicates.contains(&row.entry.label) {
                        format!("#{} {}", owner.plugin_id, row.entry.label)
                    } else {
                        row.entry.label.clone()
                    },
                    published: Some(token),
                    ..Default::default()
                });
            }
        }
        viewer.menu = Some(MenuRequest {
            id: context.request_id,
            pane: context.pane_id,
            hook,
            handles,
            chosen: None,
        });
        Ok(())
    }

    pub(crate) fn check_menu_answer(
        &self,
        request: ContextMenuRequestId,
        items: &[ContextMenuItem],
    ) -> Result<()> {
        let state = self.ui_registry()?.0.lock().unwrap();
        let hook = state.owner(self, self.client_id)?;
        let menu = state
            .viewers
            .get(&self.client_id)
            .and_then(|viewer| viewer.menu.as_ref())
            .filter(|menu| menu.id == request && menu.hook == hook)
            .context("only the bound hook can answer its context menu request")?;
        for handle in items.iter().filter_map(|item| item.published.as_ref()) {
            anyhow::ensure!(
                menu.handles.contains_key(handle),
                "invalid published menu entry"
            );
        }
        Ok(())
    }

    // Last check inside the pinned runtime, after any pending peer retirement.
    pub(crate) fn admit_menu_choice(&self, id: &str, request: ContextMenuRequestId) -> bool {
        let Some(ui) = &self.ui else { return false };
        let mut state = ui.0.lock().unwrap();
        let client = self.client_id;
        let Ok(owner) = state.owner(self, client) else {
            return false;
        };
        let Some((action, _)) = state
            .viewers
            .get(&client)
            .and_then(|viewer| viewer.menu.as_ref())
            .filter(|menu| menu.id == request)
            .and_then(|menu| menu.chosen.as_ref())
        else {
            return false;
        };
        if action.owner() != &owner
            || action.key.1 != id
            || !action.menu_current(&state)
            || !self
                .subscriptions
                .lock()
                .unwrap()
                .contains(&EventType::ContextMenuEntryActivated)
        {
            return false;
        }
        state.viewers.get_mut(&client).unwrap().menu = None;
        true
    }
}

impl Registry {
    pub(crate) fn choose_menu_entry(
        &self,
        client: ClientId,
        request: ContextMenuRequestId,
        pane: PaneId,
        handle: &str,
        live: Weak<()>,
    ) -> Option<Action> {
        let mut state = self.0.lock().unwrap();
        let menu = state.viewers.get_mut(&client)?.menu.as_mut()?;
        if menu.id != request
            || menu.pane != pane
            || menu.chosen.is_some()
            || live.strong_count() == 0
        {
            return None;
        }
        let action = menu.handles.remove(handle)?;
        menu.handles.clear();
        menu.chosen = Some((action.clone(), live));
        action.menu_current(&state).then_some(action)
    }
}

impl Action {
    pub(super) fn menu_current(&self, state: &State) -> bool {
        let Some(menu) = state
            .viewers
            .get(&self.client)
            .and_then(|viewer| viewer.menu.as_ref())
        else {
            return false;
        };
        self.menu_request == Some(menu.id)
            && menu
                .chosen
                .as_ref()
                .is_some_and(|(choice, live)| choice == self && live.strong_count() != 0)
            && sees(
                state.targets.read().get(&self.client),
                Target::Pane(menu.pane),
            )
            && state
                .menus
                .get(&self.key)
                .is_some_and(|row| row.revision == self.revision && row.visible(self.client))
    }
}
