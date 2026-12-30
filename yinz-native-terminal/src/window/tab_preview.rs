//! The decoder and all pointer, selection and typing paths stay on the live frame.
//! Only the final copy to the window can show a different tab.
use super::*;
use crate::emulation::screen_buffer::TermSize;
use crate::emulation::terminal::{NavigationBoundary, NavigationProgress};
use crate::render::scene::Rect;
use yinz_types::structured_render::{
    Navigation, NavigationAction, PaneGrids, PaneMetrics, PaneRect,
};

const MAX_TABS: usize = 3;
const PIXEL_BUDGET: u64 = 96 * 1024 * 1024;
const CLICK_LIFETIME: Duration = Duration::from_millis(500);

#[derive(PartialEq)]
struct Layout {
    connection: u64,
    generation: u64,
    grid: TermSize,
    metrics: PaneMetrics,
}

struct Pending {
    boundary: NavigationBoundary,
    destination: String,
    click_expiry: Option<Instant>,
}

struct SnapshotBar {
    token: u64,
    area: Rect,
    stale: bool,
}

struct Snapshot {
    bars: Vec<SnapshotBar>,
    fullscreen: bool,
    content: Vec<(PaneRect, TextScale, u8)>,
}

// Binding epochs and tokens can change without moving any pixels. Compare
// the underlying panes in paint order, leaving bar validation to bar_removed.
fn content_layout<'a>(
    nav: &'a Navigation,
    grids: &'a PaneGrids,
    panes: &'a [PaneRect],
) -> impl Iterator<Item = (PaneRect, TextScale, u8)> + 'a {
    use yinz_types::structured_render::{PANE_FLOATING, PANE_FRAMED, PANE_PLUGIN_UI};

    grids.panes.iter().zip(panes).filter_map(|(grid, pane)| {
        if pane.popup()
            || grid.bar
            || (pane.plugin_ui() && !nav.non_navigation_plugins.contains(&grid.token))
        {
            return None;
        }
        let mut rect = *pane;
        rect.flags &= PANE_FLOATING | PANE_FRAMED | PANE_PLUGIN_UI;
        Some((rect, grid.scale, grid.header))
    })
}

fn bar_removed(
    saved: &[SnapshotBar],
    nav: &Navigation,
    grids: &PaneGrids,
    panes: &[PaneRect],
) -> bool {
    // A new plugin token may be a replacement still waiting for hits. Keep
    // the validated texture until that pane can be classified.
    let missing = saved.iter().any(|bar| {
        !grids.panes.iter().any(|grid| grid.token == bar.token)
            || nav.non_navigation_plugins.contains(&bar.token)
    });
    missing
        && !grids.panes.iter().zip(panes).any(|(grid, pane)| {
            !pane.popup()
                && (grid.bar || pane.plugin_ui())
                && !nav.non_navigation_plugins.contains(&grid.token)
                && !nav.bars.iter().any(|(token, _)| *token == grid.token)
                && !saved.iter().any(|bar| bar.token == grid.token)
        })
}

fn fullscreen_terminal(state: &TerminalState) -> bool {
    let Some(grids) = &state.pane_grids else {
        return false;
    };
    let mut panes = state
        .geometry()
        .panes
        .iter()
        .zip(&grids.panes)
        .filter(|(pane, _)| !pane.popup());
    matches!((panes.next(), panes.next()), (Some((pane, grid)), None)
        if !pane.plugin_ui() && !pane.floating() && !grid.bar
            && pane.x == 0 && pane.y == 0
            && usize::from(pane.cols) == state.size().cols
            && usize::from(pane.rows) == state.size().rows
            && state.navigation().is_some_and(|nav| nav.bars.is_empty()))
}

#[derive(Default)]
pub(super) struct Tabs {
    layout: Option<Layout>,
    size: Option<(u32, u32)>,
    recent: Vec<String>,
    snapshots: HashMap<String, Snapshot>,
    displayed: Option<u64>,
    pending: Option<Pending>,
    order: Vec<String>,
    shortcuts: Vec<(yinz_types::keys::KeyWithModifier, NavigationAction)>,
}

impl Tabs {
    pub(super) fn clear_snapshots(&mut self) {
        self.recent.clear();
        self.snapshots.clear();
        self.pending = None;
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref()?.click_expiry
    }

    fn destination(&self, state: &TerminalState, message: &ClientToServerMsg) -> Option<String> {
        let nav = state.navigation()?;
        match message {
            ClientToServerMsg::Key { key, raw_bytes, .. } => {
                let from = match &self.pending {
                    // A plugin can handle a click after the key. There is no reliable base.
                    Some(pending) if pending.click_expiry.is_some() => return None,
                    Some(pending) => &pending.destination,
                    None => &nav.active,
                };
                let n = nav.order.len();
                let delta = match nav.shortcut(key, raw_bytes)? {
                    NavigationAction::NextTab => 1,
                    NavigationAction::PreviousTab => n - 1,
                    NavigationAction::Focus(_) => return None,
                };
                let index = nav.order.iter().position(|id| id == from)?;
                (n > 1).then(|| nav.order[(index + delta) % n].clone())
            },
            ClientToServerMsg::PaneMouse(mouse) => state
                .navigation_click(self.displayed?, *mouse)
                .map(str::to_owned),
            _ => None,
        }
    }

    // Each texture contains the whole frame, including the indicator and any
    // composited media. No image handles, decoder buffers or glyphs are pinned.
    pub(super) fn prepare(
        &mut self,
        state: &TerminalState,
        size: (u32, u32),
        clean: bool,
    ) -> Option<&str> {
        self.displayed = None;
        if self.size != Some(size) {
            self.size = Some(size);
            self.clear_snapshots();
        }
        if !clean || self.layout.is_none() {
            return None;
        }
        let nav = state.navigation()?;
        let pixels = u64::from(size.0) * u64::from(size.1);
        let capacity = (PIXEL_BUDGET / 4).checked_div(pixels)?.min(MAX_TABS as u64) as usize;
        if capacity == 0 {
            return None;
        }
        if self.recent.last() != Some(&nav.active) {
            self.recent.retain(|id| id != &nav.active);
            if self.recent.len() == capacity {
                // A late intermediate frame can arrive before the last shortcut
                // is acknowledged. Skip capture if it would evict the preview.
                if self.preview() == Some(self.recent[0].as_str()) {
                    return None;
                }
                self.snapshots.remove(&self.recent.remove(0));
            }
            self.recent.push(nav.active.clone());
        }
        self.preview()
            .or_else(|| self.recent.last().map(String::as_str))
    }

    pub(super) fn copy_tab(
        &self,
        preview: Option<&str>,
        live: Option<&str>,
        paints: &Paints,
        show: impl FnOnce(&str, &[Rect]),
    ) {
        if let Some(id) = preview {
            show(id, &self.indicator(id, paints));
        } else if let Some(id) = live {
            show(id, &[]);
        }
    }

    // A confirmed texture includes its own bar. After a group edit, cover
    // that bar in its original location and show one mark per current tab.
    pub(super) fn indicator(&self, id: &str, paints: &Paints) -> Vec<Rect> {
        let Some(snapshot) = self.snapshots.get(id) else {
            return vec![];
        };
        let Some(active) = self.order.iter().position(|tab| tab == id) else {
            return vec![];
        };
        let mut rects = vec![];
        for bar in snapshot.bars.iter().filter(|bar| bar.stale) {
            let area = bar.area;
            rects.push(area);
            // Centre a visible subset on the destination if even one pixel
            // per tab would spill outside the bar.
            let total = self.order.len() as u32;
            let count = total.min(area.width);
            let first = (active as u32).saturating_sub(count / 2).min(total - count);
            let pitch = (area.width / count).min(area.height);
            let start = area.x + (area.width - count * pitch) as i32 / 2;
            let muted = std::array::from_fn(|i| paints.foreground[i].midpoint(area.color[i]));
            for index in 0..count {
                let selected = first + index == active as u32;
                let height = (area.height / if selected { 3 } else { 8 }).max(1);
                rects.push(Rect {
                    x: start + (index * pitch) as i32,
                    y: area.y + (area.height - height) as i32 / 2,
                    width: (pitch * 3 / 4).max(1),
                    height,
                    color: if selected { paints.foreground } else { muted },
                });
            }
        }
        rects
    }

    pub(super) fn preview(&self) -> Option<&str> {
        let target = &self.pending.as_ref()?.destination;
        self.snapshots
            .contains_key(target)
            .then_some(target.as_str())
    }

    #[cfg(feature = "attachment-test-support")]
    pub(super) fn retained_ids(&self) -> &[String] {
        &self.recent
    }

    pub(super) fn retain(&self, renderer: &mut Renderer, size: (u32, u32)) {
        renderer.retain_tabs(&self.recent, size);
    }
}

pub(super) enum TabDisplay {
    Live,
    Preview,
    Obscured,
}

impl TabDisplay {
    pub(super) fn visible(preview: Option<&str>) -> Self {
        if preview.is_some() {
            Self::Preview
        } else {
            Self::Live
        }
    }
}

impl App {
    pub(super) fn present_tab(&mut self, display: TabDisplay) {
        self.preview_visible = matches!(display, TabDisplay::Preview);
        // Only a live, unobscured bar can supply navigation hits.
        self.tabs.displayed = match display {
            TabDisplay::Live => self.state.applied_seq(),
            _ => None,
        };
    }

    pub(super) fn dismiss_tab_preview(&mut self) {
        self.tabs.pending = None;
        self.pacer.schedule();
    }

    pub(super) fn prepare_tab_capture(
        &mut self,
        size: (u32, u32),
        origin: (i32, i32),
        band: Option<Band>,
    ) -> bool {
        let (Some(nav), Some(grids)) = (self.state.navigation(), &self.state.pane_grids) else {
            return false;
        };
        let previous = self.tabs.snapshots.get(&nav.active);
        let cell = self.cache.metrics();
        let extend = self.settings.padding_color_mode() == PaddingColor::Extend;
        let panes = &self.state.geometry().panes;
        let mut bars = vec![];
        for (grid, pane) in grids.panes.iter().zip(panes) {
            // A status pane can also set grid.bar. Only a navigation token
            // can establish a new tab bar.
            let token = grid.token;
            let current = nav.bars.iter().any(|(id, _)| *id == token);
            let saved =
                previous.and_then(|snapshot| snapshot.bars.iter().find(|bar| bar.token == token));
            if !current {
                if token != 0 && nav.non_navigation_plugins.contains(&token) {
                    continue;
                }
                if saved.is_none() {
                    // Without an identified bar we cannot mask stale tiles,
                    // even on the first draw after eviction or resize.
                    if grid.bar || pane.plugin_ui() {
                        return false;
                    }
                    continue;
                }
            }
            let top = u32::from(pane.content_y());
            let bottom = top + u32::from(pane.content_rows());
            let edge = |row: u32| match band {
                Some(_) if row == 0 => 0,
                Some(band) if row < band.rows => band.origin.1 + (row * band.pitch) as i32,
                Some(band) if row == band.rows => band.height as i32,
                None if extend && row == 0 => 0,
                _ if extend && row as usize == self.state.size().rows => size.1 as i32,
                _ => origin.1 + (row * cell.height) as i32,
            };
            let extend_sides = extend || band.is_some_and(|band| top < band.rows);
            let column = |col: u32| match col {
                0 if extend_sides => 0,
                _ if extend_sides && col as usize == self.state.size().cols => size.0 as i32,
                _ => origin.0 + (col * cell.width) as i32,
            };
            let left = u32::from(pane.content_x());
            let right = left + u32::from(pane.content_cols());
            if edge(bottom) > edge(top) && column(right) > column(left) {
                let area = Rect {
                    x: column(left),
                    y: edge(top),
                    width: (column(right) - column(left)) as u32,
                    height: (edge(bottom) - edge(top)) as u32,
                    color: self.paints.background,
                };
                // While the plugin catches up with a group edit, carry only
                // drawing geometry and its stale flag, never hit targets.
                let stale = if current {
                    false
                } else if let Some(bar) = saved.filter(|bar| {
                    bar.area.x == area.x
                        && bar.area.y == area.y
                        && bar.area.width == area.width
                        && bar.area.height == area.height
                }) {
                    bar.stale
                } else {
                    return false;
                };
                bars.push(SnapshotBar { token, area, stale });
            }
        }
        self.tabs.snapshots.insert(
            nav.active.clone(),
            Snapshot {
                bars,
                fullscreen: fullscreen_terminal(&self.state),
                content: content_layout(nav, grids, panes).collect(),
            },
        );
        true
    }

    /// Both direct reports and input released from behind a paste come here once.
    pub(super) fn write_tab_input(&mut self, message: ClientToServerMsg) -> Result<()> {
        let counted = message.is_counted_input();
        // A press and its release form one click, even in the same event batch.
        let release = self.tabs.deadline().is_some()
            && matches!(&message,
            ClientToServerMsg::PaneMouse(mouse)
                if mouse.event.event_type == MouseEventType::Release && mouse.event.left);
        // A redirect can start a sequence before the held-prefix frame arrives.
        // Every key under uncertain routing can itself consume or extend it.
        let uncertain = self.connection_geometry.tab_routing_pending.is_some();
        let changes_routing = if let ClientToServerMsg::Key { key, .. } = &message {
            uncertain
                || self.state.navigation().is_some_and(|nav| {
                    nav.held_prefix
                        || nav
                            .redirects
                            .as_ref()
                            .is_some_and(|keys| keys.contains(key))
                })
        } else {
            false
        };
        let destination = if matches!(message, ClientToServerMsg::Key { .. })
            && (uncertain || self.prefix_consumed())
        {
            None
        } else {
            self.tabs.destination(&self.state, &message)
        };
        if !self.write_message(message, destination.is_some())? || release {
            return Ok(());
        }
        let count = counted.then(|| self.connection_geometry.sent.get());
        if changes_routing {
            self.connection_geometry.tab_routing_pending = count;
        }
        let previous = self.tabs.pending.take();
        self.state.supersede_navigation();
        if self.tabs.layout.is_some()
            && let Some(destination) = destination
            && let Some(boundary) = self.state.navigation_boundary(count)
        {
            self.tabs.pending = Some(Pending {
                boundary,
                destination,
                click_expiry: count.is_none().then(|| Instant::now() + CLICK_LIFETIME),
            });
        }
        if previous.is_some() || self.tabs.pending.is_some() {
            self.pacer.schedule();
        }
        Ok(())
    }

    pub(super) fn reconcile_tabs(&mut self, now: Instant) {
        let Some(nav) = self
            .state
            .navigation()
            .filter(|_| matches!(self.endpoint, session::Endpoint::Forwarded(_)))
        else {
            self.tabs = Tabs::default();
            return;
        };
        let Some(grids) = &self.state.pane_grids else {
            self.tabs = Tabs::default();
            return;
        };
        if nav.redirects.is_some()
            && self
                .connection_geometry
                .tab_routing_pending
                .is_some_and(|count| self.state.handled_inputs() >= count)
        {
            self.connection_geometry.tab_routing_pending = None;
        }
        let layout = Layout {
            connection: self.connection_id,
            generation: self.state.negotiation_generation(),
            grid: self.state.size(),
            metrics: PaneMetrics {
                epoch: 0,
                ..grids.metrics
            },
        };
        let tabs = &mut self.tabs;
        if tabs.layout.as_ref() != Some(&layout) {
            *tabs = Tabs {
                layout: Some(layout),
                ..Default::default()
            };
        }
        if tabs.order != nav.order || tabs.shortcuts != nav.shortcuts {
            tabs.recent.retain(|id| nav.order.contains(id));
            tabs.snapshots.retain(|id, snapshot| {
                if tabs.order != nav.order {
                    for bar in &mut snapshot.bars {
                        bar.stale = true;
                    }
                }
                tabs.recent.contains(id)
            });
            tabs.order.clone_from(&nav.order);
            tabs.shortcuts.clone_from(&nav.shortcuts);
            tabs.pending = None;
        }
        // Geometry can change without a resize. Retire incompatible pixels
        // even if an animation or selection prevents capture on this draw.
        let panes = &self.state.geometry().panes;
        if let Some(snapshot) = tabs.snapshots.get(&nav.active)
            && (content_layout(nav, grids, panes).ne(snapshot.content.iter().copied())
                || snapshot.fullscreen != fullscreen_terminal(&self.state)
                || bar_removed(&snapshot.bars, nav, grids, panes))
        {
            tabs.snapshots.remove(&nav.active);
        }
        if let Some(pending) = &tabs.pending {
            match self.state.navigation_progress(&pending.boundary) {
                NavigationProgress::Waiting if tabs.deadline().is_none_or(|at| at > now) => return,
                // Only a covering key ack with the requested incarnation confirms.
                // A mismatch, a click repaint and expiry all just reveal live pixels.
                NavigationProgress::Handled if nav.active == pending.destination => {},
                _ => self.state.supersede_navigation(),
            }
            tabs.pending = None;
        }
    }
}
