//! Guest JSON is already literal. Keep it out of Value::deserialize, which
//! interprets a private RawValue key as syntax. Leave empty objects in place
//! so the normal reader still checks the surrounding record and map types.
use super::{ReplyModel, TypedReply};
use anyhow::{Context, Result};
use serde_json::Value;
use yinz_types::{data::PaneMetadataMap, internal_ids::TabPosition, pane_tabs::PaneTabsInfo};

#[derive(Clone, Copy)]
enum Location {
    Pane,
    Tabs,
    SessionPane {
        session: usize,
        position: TabPosition,
        pane: usize,
    },
}

impl Location {
    fn field(self, reply: &mut TypedReply, tab: Option<usize>) -> Option<&mut PaneMetadataMap> {
        fn descriptor(group: &mut PaneTabsInfo, index: usize) -> Option<&mut PaneMetadataMap> {
            Some(&mut group.tabs.get_mut(index)?.descriptor.metadata)
        }
        let pane = match (self, reply) {
            (Self::Tabs, TypedReply::PaneTabs(group)) => return descriptor(group.as_mut()?, tab?),
            (Self::Pane, TypedReply::PaneInfo(pane)) => pane.as_mut()?,
            (
                Self::SessionPane {
                    session,
                    position,
                    pane,
                },
                TypedReply::SessionList(list),
            ) => {
                let live = list.live_sessions.get_mut(session)?;
                live.panes.panes.get_mut(&position)?.get_mut(pane)?
            },
            _ => return None,
        };
        match tab {
            Some(index) => descriptor(pane.pane_tabs.as_mut()?, index),
            None => Some(&mut pane.metadata),
        }
    }
}

#[derive(Default)]
pub(super) struct Metadata {
    entries: Vec<(Location, Option<usize>, PaneMetadataMap)>,
}

pub(super) fn take(model: ReplyModel, value: &mut Value) -> Result<Metadata> {
    let mut metadata = Metadata::default();
    match model {
        ReplyModel::PaneInfo => metadata.pane(Location::Pane, value),
        ReplyModel::PaneTabs => metadata.tabs(Location::Tabs, value),
        ReplyModel::SessionList => {
            if let Some(Value::Array(sessions)) = value.get_mut("live_sessions") {
                for (session, live) in sessions.iter_mut().enumerate() {
                    let Some(Value::Object(groups)) = live.pointer_mut("/panes/panes") else {
                        continue;
                    };
                    for (key, group) in groups {
                        let Some(panes) = group.as_array_mut() else {
                            continue;
                        };
                        let position = key.parse().context("read pane manifest position")?;
                        for (pane, value) in panes.iter_mut().enumerate() {
                            metadata.pane(
                                Location::SessionPane {
                                    session,
                                    position,
                                    pane,
                                },
                                value,
                            );
                        }
                    }
                }
            }
        },
        _ => {},
    }
    Ok(metadata)
}

impl Metadata {
    fn pane(&mut self, location: Location, pane: &mut Value) {
        self.detach(location, None, pane);
        if let Some(tabs) = pane.get_mut("pane_tabs") {
            self.tabs(location, tabs);
        }
    }

    fn tabs(&mut self, location: Location, group: &mut Value) {
        if let Some(Value::Array(tabs)) = group.get_mut("tabs") {
            for (index, tab) in tabs.iter_mut().enumerate() {
                if let Some(descriptor) = tab.get_mut("descriptor") {
                    self.detach(location, Some(index), descriptor);
                }
            }
        }
    }

    fn detach(&mut self, location: Location, tab: Option<usize>, record: &mut Value) {
        if let Some(Value::Object(map)) = record.get_mut("metadata")
            && !map.is_empty()
        {
            self.entries
                .push((location, tab, std::mem::take(map).into_iter().collect()));
        }
    }

    pub(super) fn restore(self, reply: &mut TypedReply) -> Result<()> {
        for (location, tab, entries) in self.entries {
            *location
                .field(reply, tab)
                .context("missing metadata destination")? = entries;
        }
        Ok(())
    }
}
