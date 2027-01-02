//! Holding a native client's frames back while its window is full, and knowing whether what it
//! shows is out of date as a result.
use super::*;

/// What the frames withheld from a client would have done, kept until one repaint replaces them.
/// Their cells and deltas are never stored or merged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SkippedFrames {
    /// One of them cleared the display, so the repaint has to as well.
    pub cleared: bool,
    /// One of them rang the bell. The repaint rings it once.
    pub(super) bell: bool,
}

/// Reads instructions as `CursorControl` does, and notices everything they do besides.
struct Sideband<'a> {
    control: CursorControl<'a>,
    bell: bool,
    /// A title, a directory report or anything else the client would have received.
    other: bool,
}

impl vte::Perform for Sideband<'_> {
    fn print(&mut self, _: char) {
        self.other = true;
    }
    fn execute(&mut self, byte: u8) {
        if byte == 7 {
            self.bell = true;
        } else {
            self.other = true;
        }
    }
    fn hook(&mut self, _: &vte::Params, _: &[u8], _: bool, _: char) {
        self.other = true;
    }
    fn osc_dispatch(&mut self, _: &[&[u8]], _: bool) {
        self.other = true;
    }
    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        let first = params.iter().next().map_or(0, |param| param[0]);
        match (action, intermediates) {
            ('H' | 'f', []) | ('q', [b' ']) => {},
            ('h' | 'l', [b'?']) if first == 25 => {},
            ('J', []) if first == 2 => {},
            // Every chunk states its own style, so a reset between them changes nothing.
            ('m', []) if first == 0 && params.len() <= 1 => {},
            _ => self.other = true,
        }
        self.control
            .csi_dispatch(params, intermediates, ignore, action);
    }
}

impl NativeRenderState {
    /// What this client missed, while what it shows is out of date.
    pub fn skipped_frames(&self) -> Option<SkippedFrames> {
        self.skipped
    }
}

impl Output {
    /// A portable client can lose its last placement before the image has
    /// finished uploading. In that case there is no host image to delete, but
    /// a text-free pass still needs to cancel the transfer.
    pub fn has_pending_kitty_cancels(&self, client: ClientId, state: &NativeRenderState) -> bool {
        !state.transfers.is_empty()
            && self.client_kitty_chunks.get(&client).is_some_and(|panes| {
                state.transfers.iter().any(|transfer| {
                    transfer
                        .waiting
                        .iter()
                        .any(|(pane, _)| panes.get(pane).is_some_and(Vec::is_empty))
                })
            })
    }

    /// Drop everything this pass composed for a native client, before anything is serialized, so
    /// that its state keeps describing what it last received. Returns whether what it shows is
    /// now out of date, which lasts until its next frame. Set its geometry first, as for a frame.
    ///
    /// The pass is compared with what the client last received. Cells always count as a change,
    /// also from a layer that only redraws itself on every pass. `changed` reports a change the
    /// output does not hold.
    pub fn withhold_client(
        &mut self,
        client: ClientId,
        state: &mut NativeRenderState,
        size: Option<Size>,
        presentation: Option<Presentation>,
        changed: bool,
    ) -> bool {
        let chunks = self.client_character_chunks.remove(&client);
        let composed = chunks.is_some();
        let instructions = [
            self.pre_vte_instructions.remove(&client),
            self.post_vte_instructions.remove(&client),
        ];
        let marked_clear = self.clients_with_cleared_host_display.remove(&client);
        let popups = self.native_popups.remove(&client).unwrap_or_default();
        let local = self.pane_local.remove(&client);
        let sixels = self.sixel_chunks.remove(&client).unwrap_or_default();
        let kitty_chunks = self.client_kitty_chunks.remove(&client).unwrap_or_default();
        let kitty_rendered = self
            .client_rendered_kitty_panes
            .remove(&client)
            .unwrap_or_default();
        let kitty_updated = self.client_updated_kitty_placements.remove(&client);
        let kitty_visible = self.client_kitty_visible_panes.remove(&client);
        let geometry = self.native_geometry.remove(&client);
        self.native_scroll.remove(&client);
        self.overlay_kitty_tags.remove(&client);
        self.changeable_panes.remove(&client);
        let tab_groups = self.tab_groups_shown.remove(&client);

        let mut stale = changed || state.skipped.is_some();
        let mut skipped = state.skipped.unwrap_or_default();
        if composed {
            let size = size.unwrap_or(DEFAULT_CLIENT_SIZE);
            let mut cursor = state.cursor;
            let mut sideband = Sideband {
                control: CursorControl {
                    cursor: &mut cursor,
                    clear: false,
                },
                bell: false,
                other: false,
            };
            for instruction in instructions.iter().flatten().flatten() {
                vte::Parser::new().advance(&mut sideband, instruction.as_bytes());
            }
            let Sideband {
                control: CursorControl { clear, .. },
                bell,
                other,
            } = sideband;
            let cleared = marked_clear
                || clear
                || state.size != Some(size)
                || state.presentation != presentation;
            skipped.cleared |= cleared;
            skipped.bell |= bell;
            let features = state.agreement.features;
            let kitty = self.sends_kitty(client, state);
            stale = stale
                || cleared
                || bell
                || other
                || cursor != state.cursor
                || chunks.is_some_and(|chunks| !chunks.is_empty())
                || local.as_ref().is_some_and(|local| {
                    local.has_rows()
                        || (features & caps::PANE_GRIDS != 0 && state.grid.differs(local))
                })
                || (features & caps::TALL_TABS != 0 && state.grid.tab_groups != tab_groups)
                || (features & caps::SIXEL != 0
                    && sixels.iter().any(|group| !group.chunks.is_empty()))
                || (kitty
                    && (kitty_chunks.values().any(|chunks| !chunks.is_empty())
                        || kitty_updated.is_some_and(|placements| !placements.is_empty())
                        || self.owes_kitty_change(
                            client,
                            state,
                            &kitty_rendered,
                            kitty_visible.as_ref(),
                        )))
                || (features & caps::GEOMETRY != 0
                    && geometry.is_some_and(|geometry| {
                        let panes = place_geometry(
                            geometry.panes.into_iter().chain(popups),
                            native_clip(size, presentation),
                            presentation.map_or((0, 0), Presentation::offset),
                        )
                        .map(|(_, rect)| rect)
                        .collect();
                        state.last_geometry != Some(GeometryRecord { panes })
                    }));
        }
        state.skipped = stale.then_some(skipped);
        stale
    }

    /// Whether a pass without Kitty chunks for this client still takes an image off its screen:
    /// one was freed, or the pane that placed it was hidden or rendered without it.
    fn owes_kitty_change(
        &self,
        client: ClientId,
        state: &NativeRenderState,
        rendered: &HashSet<PaneId>,
        visible: Option<&HashSet<PaneId>>,
    ) -> bool {
        let store = self.kitty_image_store.borrow();
        let gone = |pane: &PaneId| {
            rendered.contains(pane) || visible.is_some_and(|visible| !visible.contains(pane))
        };
        self.kitty_host_state
            .borrow()
            .get(&client)
            .is_some_and(|host| {
                host.transmitted
                    .iter()
                    .any(|(key, record)| !raster_is_current(&store, key, record.raster_revision))
                    || host.live_placements.keys().any(|key| gone(&key.pane_id))
                    || host.held.iter().any(|(key, held)| {
                        gone(&key.pane_id)
                            || held
                                .deferred
                                .is_some_and(|id| store.raster_revision(id).is_none())
                    })
            })
            || state.transfers.iter().any(|transfer| {
                !raster_is_current(&store, &transfer.key, transfer.raster_revision)
                    || transfer.waiting.iter().any(|(pane, _)| gone(pane))
            })
    }
}
