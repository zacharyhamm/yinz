//! Declarative agent card registrations. A section reservation alone never authorizes a card.
use super::{valid_label, PluginId, WebHost};
use crate::yinz_exports::web_agents::valid_annotation_key;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::{PermissionType, WebAgentCard};

const MAX_CARDS: usize = 8;
const MAX_PER_PLUGIN: usize = 4;

type Grants = Arc<Mutex<Option<HashSet<PermissionType>>>>;

#[derive(Debug)]
pub(super) struct Registration {
    plugin: PluginId,
    pub(super) generation: u64,
    mapping: WebAgentCard,
    revision: uuid::Uuid,
    // Builtins have all permissions. For other plugins retain the live grants, not a copy.
    grants: Option<Grants>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PublishedCard {
    pub plugin: PluginId,
    pub mapping: WebAgentCard,
    pub registration: String,
    pub revision: uuid::Uuid,
}

impl Registration {
    fn published(&self, state: &super::State) -> Option<PublishedCard> {
        let section = self.owned_section(state)?;
        self.permitted().then(|| PublishedCard {
            plugin: self.plugin,
            mapping: self.mapping.clone(),
            registration: section.registration.clone(),
            revision: self.revision,
        })
    }

    fn owned_section<'a>(&self, state: &'a super::State) -> Option<&'a super::Section> {
        state.sections.iter().find(|s| {
            s.plugin == self.plugin
                && s.id == self.mapping.section
                && WebHost::live_in(state, s).is_some_and(|live| live.generation == self.generation)
        })
    }

    fn permitted(&self) -> bool {
        let Some(grants) = &self.grants else {
            return true;
        };
        grants.lock().is_ok_and(|permissions| {
            permissions.as_ref().is_some_and(|p| {
                p.contains(&PermissionType::ReadApplicationState)
                    && p.contains(&PermissionType::RunCommands)
            })
        })
    }
}

fn token(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
}

pub(super) fn prune(state: &mut super::State) {
    state.cards.retain(|card| {
        state
            .sections
            .iter()
            .any(|s| s.plugin == card.plugin && s.id == card.mapping.section)
    });
}

impl WebHost {
    pub(crate) fn register_agent_card(
        &self,
        plugin: PluginId,
        generation: u64,
        mapping: WebAgentCard,
        grants: Option<Grants>,
    ) -> Result<()> {
        anyhow::ensure!(
            token(&mapping.id)
                && super::valid_section_id(&mapping.section)
                && valid_annotation_key(&mapping.key)
                && (1..=4).contains(&mapping.label.len())
                && mapping.label.iter().all(|part| token(&part.field)
                    && part.prefix.len() <= 32
                    && !part.prefix.chars().any(char::is_control))
                && mapping
                    .action
                    .as_ref()
                    .is_none_or(|a| token(&a.id) && valid_label(&a.label))
                && mapping
                    .inspector_label
                    .as_ref()
                    .is_none_or(|label| { mapping.link.is_some() && valid_label(label) })
                && mapping.timeline.as_ref().is_none_or(|timeline| {
                    (!timeline.run_link || mapping.link.is_some())
                        && (timeline.run_link || timeline.event_field.is_some())
                        && timeline.action.as_ref().is_none_or(|a| {
                            timeline.event_field.is_some() && token(&a.id) && valid_label(&a.label)
                        })
                        && timeline.event_field.as_deref().is_none_or(token)
                })
                && mapping
                    .link
                    .as_ref()
                    .is_none_or(|link| token(&link.page) && token(&link.field)),
            "invalid agent card mapping"
        );
        let mut state = self.state();
        if !Self::sections_active_in(&state) {
            return Ok(());
        }
        let card = Registration {
            plugin,
            generation,
            mapping,
            revision: uuid::Uuid::new_v4(),
            grants,
        };
        anyhow::ensure!(
            card.owned_section(&state).is_some(),
            "agent card requires this instance's live web section"
        );
        if let Some(old) = state
            .cards
            .iter_mut()
            .find(|c| c.plugin == plugin && c.mapping.id == card.mapping.id)
        {
            *old = card;
        } else {
            anyhow::ensure!(
                state.cards.len() < MAX_CARDS
                    && state.cards.iter().filter(|c| c.plugin == plugin).count() < MAX_PER_PLUGIN,
                "too many agent card mappings"
            );
            state.cards.push(card);
            // Stable sort keeps each publisher's registration order, even after a replacement.
            state.cards.sort_by_key(|c| c.plugin);
        }
        Ok(())
    }

    /// Called once after the native snapshot, including any wait for labels. Check each
    /// publisher independently even when another publisher selected the same key.
    pub(crate) fn agent_cards(&self, app: PluginId, generation: Option<u64>) -> Vec<PublishedCard> {
        self.agent_card_snapshot(app, generation, false).0
    }

    /// Take the section directory and the mappings under the same lock. This read
    /// must not acknowledge the app's separate page-publication notices.
    pub(crate) fn agent_card_snapshot(
        &self,
        app: PluginId,
        generation: Option<u64>,
        include_sections: bool,
    ) -> (Vec<PublishedCard>, Option<Vec<super::WebSection>>) {
        let state = self.state();
        if !Self::sections_active_in(&state)
            || state.target != Some(app)
            || generation.is_none()
            || Self::selected_in(&state, app) != generation
        {
            return (Vec::new(), None);
        }
        let cards = state
            .cards
            .iter()
            .filter_map(|card| card.published(&state))
            .collect();
        (
            cards,
            include_sections.then(|| Self::section_directory(&state)),
        )
    }

    /// The executor has already resolved the path. Check the publisher and its live
    /// grants again before reading any selected data and before guest delivery.
    pub(crate) fn action_card(
        &self,
        plugin: PluginId,
        generation: u64,
        section: &str,
        id: &str,
    ) -> Option<PublishedCard> {
        let state = self.state();
        if !Self::sections_active_in(&state) {
            return None;
        }
        state
            .cards
            .iter()
            .find(|c| {
                c.plugin == plugin
                    && c.generation == generation
                    && c.mapping.section == section
                    && c.mapping.id == id
            })?
            .published(&state)
    }
}
