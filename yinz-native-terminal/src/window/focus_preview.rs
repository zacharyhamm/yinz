//! A draw-only outline. The session still owns the cursor, focus and all input routing.
use super::*;
use crate::render::scene::Rect;
use yinz_types::data::{BareKey, KeyModifier};
use yinz_types::geometry::Direction;
use yinz_types::render_negotiation as caps;
use yinz_types::structured_render::{
    NavigationAction, PaneGrid, PaneMouse, PaneRect, PANE_FOCUSED,
};

pub(super) struct Pending {
    tab: String,
    layout: Vec<(PaneRect, PaneGrid)>,
    // Applied token followed by outstanding destinations, including repeats.
    // An empty path means the destination is unknown.
    path: Vec<u64>,
    origin: Origin,
    counted: Option<u64>,
    outline: Option<Outline>,
    expires: Instant,
}

enum Origin {
    Hover,
    Click,
    Other,
}

struct Outline {
    target: u64,
    press: Option<Position>,
}

pub(super) enum Input {
    Shortcut(Option<Direction>),
    Press(PaneMouse),
    UnmeasuredPointer,
    Hover(PaneMouse),
    Release(PaneMouse),
    Other,
}

// Wheel steps arrive as presses. Buttons can open menus and Ctrl+vertical
// wheel can resize, but ordinary terminal scrolling preserves focus and layout.
fn terminal_scroll(m: PaneMouse, layout: &[(PaneRect, PaneGrid)]) -> bool {
    let e = m.event;
    if e.left || e.middle || e.right {
        return false;
    }
    let scroll = if e.wheel_up || e.wheel_down {
        !e.ctrl
    } else {
        e.wheel_left || e.wheel_right
    };
    scroll
        && layout
            .iter()
            .any(|(r, g)| g.token == m.token && !r.plugin_ui() && !g.bar)
}

fn adjacent(a: PaneRect, b: PaneRect, direction: Direction) -> bool {
    let right = |r: PaneRect| u32::from(r.x) + u32::from(r.cols);
    let bottom = |r: PaneRect| u32::from(r.y) + u32::from(r.rows);
    let across = u32::from(a.x.max(b.x)) < right(a).min(right(b));
    let down = u32::from(a.y.max(b.y)) < bottom(a).min(bottom(b));
    match direction {
        Direction::Left => down && right(b) == u32::from(a.x),
        Direction::Right => down && right(a) == u32::from(b.x),
        Direction::Up => across && bottom(b) == u32::from(a.y),
        Direction::Down => across && bottom(a) == u32::from(b.y),
    }
}

fn unique<T>(mut items: impl Iterator<Item = T>) -> Option<T> {
    let first = items.next()?;
    items.next().is_none().then_some(first)
}

impl App {
    pub(super) fn prefix_consumed(&self) -> bool {
        self.state.navigation().is_some_and(|nav| nav.held_prefix)
            && (!self.state.negotiated(caps::INPUT_ACKS)
                || self.state.handled_inputs() != self.connection_geometry.sent.get())
    }

    pub(super) fn focus_input(&self, message: &ClientToServerMsg) -> Option<Input> {
        if !self.state.negotiated(caps::NAVIGATION) {
            return None;
        }
        Some(match message {
            ClientToServerMsg::Key { key, raw_bytes, .. } => {
                let nav = self.state.navigation()?;
                // Even a mismatch consumes a held sequence. Successful writes
                // advance sent, so a repaint before the ack cannot rearm it.
                if self.prefix_consumed() {
                    return Some(Input::Shortcut(None));
                }
                let redirects = nav.redirects.as_ref();
                match nav.shortcut(key, raw_bytes) {
                    // Without routing metadata an earlier printable command may
                    // have redirected focus. Leave relative moves to the server.
                    Some(NavigationAction::Focus(d)) if redirects.is_some() => {
                        Input::Shortcut(Some(d))
                    },
                    Some(_) => Input::Shortcut(None),
                    None if nav.held_prefix
                        || raw_bytes.as_slice() == [10]
                        || redirects.is_some_and(|keys| keys.contains(key)) =>
                    {
                        Input::Shortcut(None)
                    },
                    // Preserve legacy chord handling for older servers.
                    None if redirects.is_none()
                        && (key.key_modifiers.iter().any(|m| *m != KeyModifier::Shift)
                            || matches!(
                                key.bare_key,
                                BareKey::Left
                                    | BareKey::Right
                                    | BareKey::Up
                                    | BareKey::Down
                                    | BareKey::F(_)
                            )) =>
                    {
                        Input::Shortcut(None)
                    },
                    None => Input::Other,
                }
            },
            // Track every delivered press, including clamped hits and menu
            // requests. Only destination() decides whether to draw a press.
            ClientToServerMsg::PaneMouse(m) if m.event.event_type == MouseEventType::Press => {
                Input::Press(*m)
            },
            ClientToServerMsg::Mouse { event, .. }
            | ClientToServerMsg::Action {
                action: Action::MouseEvent { event },
                ..
            } if event.event_type == MouseEventType::Press
                || (event.event_type == MouseEventType::Motion
                    && !event.left
                    && !event.middle
                    && !event.right) =>
            {
                Input::UnmeasuredPointer
            },
            ClientToServerMsg::PaneMouse(m)
                if m.event == MouseEvent::new_left_release_event(m.event.position) =>
            {
                Input::Release(*m)
            },
            ClientToServerMsg::PaneMouse(m)
                if m.event.event_type == MouseEventType::Motion
                    && !m.event.left
                    && !m.event.middle
                    && !m.event.right =>
            {
                Input::Hover(*m)
            },
            ClientToServerMsg::PaneMouse(_)
            | ClientToServerMsg::Mouse { .. }
            | ClientToServerMsg::Action { .. }
            | ClientToServerMsg::Text(_)
            | ClientToServerMsg::Paste(_) => Input::Other,
            _ => return None,
        })
    }

    pub(super) fn pane_metrics_confirmed(&self) -> bool {
        self.state.pane_grids.as_ref().is_some_and(|g| {
            let measured = self.measured_metrics();
            g.metrics.valid()
                && g.metrics.normal == measured.normal
                && g.metrics.scaled == measured.scaled
        })
    }

    fn outline_blocked(&self) -> bool {
        let size = self.state.size();
        self.sender.is_none()
            || !self.pane_ready()
            || self.lost.borrow().is_some()
            || self.pending_switch.is_some()
            || self.picker.is_some()
            || self.connecting.is_some()
            || self.switch_notice.is_some()
            || self.swipe.is_some()
            || self.selection_dragging()
            || self.local_left_press
            || self.has_local_selection()
            || self.composition.shown().is_some()
            || self
                .connection_geometry
                .reported
                .is_some_and(|g| (g.grid.rows, g.grid.cols) != (size.rows, size.cols))
            || !self.pane_metrics_confirmed()
    }

    fn focus_layout(&self) -> Option<Vec<(PaneRect, PaneGrid)>> {
        let grids = self.state.pane_grids.as_ref()?;
        let panes = &self.state.geometry().panes;
        let size = self.state.size();
        if grids.panes.len() != panes.len()
            || panes.iter().any(|r| {
                r.popup()
                    || r.floating()
                    || r.under_floating()
                    || usize::from(r.x) + usize::from(r.cols) > size.cols
                    || usize::from(r.y) + usize::from(r.rows) > size.rows
            })
        {
            return None;
        }
        // Epoch changes on focus alone. Compare bindings without cells or focus, by token.
        let mut layout: Vec<_> = panes
            .iter()
            .zip(&grids.panes)
            .map(|(&r, g)| {
                (
                    PaneRect {
                        flags: r.flags & !PANE_FOCUSED,
                        ..r
                    },
                    g.unchanged(),
                )
            })
            .collect();
        layout.sort_unstable_by_key(|(_, g)| g.token);
        if layout.first()?.1.token == 0
            || layout
                .windows(2)
                .any(|pair| pair[0].1.token == pair[1].1.token)
        {
            return None;
        }
        Some(layout)
    }

    fn applied_focus(&self) -> Option<u64> {
        let grids = self.state.pane_grids.as_ref()?;
        unique(
            self.state
                .geometry()
                .panes
                .iter()
                .zip(&grids.panes)
                .filter(|(r, _)| r.focused() && r.selectable())
                .map(|(_, g)| g.token),
        )
    }

    fn destination(
        &self,
        input: Input,
        layout: &[(PaneRect, PaneGrid)],
        source: u64,
    ) -> Option<Outline> {
        let grids = self.state.pane_grids.as_ref()?;
        // A local selection or overlay can disappear before the next input.
        // Still track the write against the applied layout while hints are hidden.
        if self.outline_blocked() {
            return None;
        }
        let press = match input {
            Input::Shortcut(Some(_)) if self.buttons == (false, false, false) => None,
            Input::Press(m)
                if m.event == MouseEvent::new_left_press_event(m.event.position)
                    && !self.pointer_past_grid() =>
            {
                Some(m.event.position)
            },
            _ => return None,
        };
        let from = layout.iter().find(|(_, g)| g.token == source)?.0;
        let (to, grid) = if let Input::Shortcut(Some(d)) = input {
            // A stack list reserves extra title rows. Vertical moves can select
            // a hidden member before leaving the visible rectangle.
            if from.top > 1 && matches!(d, Direction::Up | Direction::Down) {
                return None;
            }
            // Multiple touching neighbors are ordered by server-only activation history.
            unique(
                layout
                    .iter()
                    .filter(|(r, _)| r.selectable() && adjacent(from, *r, d)),
            )?
        } else {
            let Input::Press(m) = input else { return None };
            let local = grids.local(self.state.geometry(), m)?;
            let candidate @ (r, g) = layout.iter().find(|(_, g)| g.token == m.token)?;
            if from.wants_mouse()
                || r.wants_mouse()
                || g.has_grid() != local.is_some()
                || !r.content_contains(
                    m.event.position.column().try_into().ok()?,
                    m.event.position.line().try_into().ok()?,
                )
            {
                return None;
            }
            candidate
        };
        if !to.selectable()
            || to.plugin_ui()
            || grid.bar
            || grid.token == source
            || to.content_rows() == 0
            || to.content_cols() == 0
            || from.plugin_ui()
            || layout.iter().any(|(r, g)| {
                g.token != grid.token && overlaps(*r, *to)
                    || g.token != source && overlaps(*r, from)
            })
        {
            return None;
        }
        Some(Outline {
            target: grid.token,
            press,
        })
    }

    fn next_focus(&self, input: Input, previous: Option<Pending>, now: Instant) -> Option<Pending> {
        let nav = self.state.navigation()?;
        let layout = self.focus_layout()?;
        let applied = self.applied_focus()?;
        let mut previous =
            previous.filter(|p| p.expires > now && p.tab == nav.active && p.layout == layout);
        let pointer = match &input {
            Input::Press(m) | Input::Hover(m) => Some(m.token),
            _ => None,
        };
        // A hover on the clicked tile can hide the hint, but cannot redirect
        // focus. Keep the click path and its original deadline through motion.
        if let Input::Hover(m) = &input
            && let Some(p) = previous.as_mut()
            && matches!(p.origin, Origin::Click)
            && p.path.last() == Some(&m.token)
        {
            p.outline = None;
            return previous;
        }
        let ordinary_hit = matches!(input, Input::Hover(_))
            || matches!(input, Input::Press(m) if m.event == MouseEvent::new_left_press_event(m.event.position)
                || terminal_scroll(m, &layout));
        if previous.is_none() && ordinary_hit && pointer == Some(applied) {
            return None;
        }
        let shortcut = matches!(input, Input::Shortcut(_));
        let origin = match input {
            Input::Hover(_) => Origin::Hover,
            Input::Press(_) => Origin::Click,
            _ => Origin::Other,
        };
        let mut path = match previous {
            // A hover may have changed focus and invalidated the grid epoch.
            // Only another hit on that same known tile agrees with either outcome.
            Some(p)
                if matches!(p.origin, Origin::Hover)
                    && matches!(p.path.as_slice(), [_, target] if Some(*target) == pointer) =>
            {
                vec![applied]
            },
            // Only shortcuts can extend a visible path. A pending move may
            // already have invalidated the grid epoch sent with a click.
            Some(p) if shortcut && p.outline.is_some() => p.path,
            // Neither the applied pane nor the pending target is a safe source.
            Some(_) => Vec::new(),
            None => vec![applied],
        };
        let outline = path
            .last()
            .and_then(|&source| self.destination(input, &layout, source));
        if let Some(hint) = &outline {
            path.push(hint.target);
        } else if let Some(token) = pointer.filter(|&t| t != 0 && t != applied && path == [applied])
        {
            // A suppressed press can still focus the hit pane. Wait for that
            // token without drawing it or predicting a move from it.
            path.push(token);
        } else {
            path.clear();
        }
        Some(Pending {
            tab: nav.active.clone(),
            path,
            origin,
            outline,
            counted: (shortcut && self.state.negotiated(caps::INPUT_ACKS))
                .then(|| self.connection_geometry.sent.get()),
            layout,
            expires: now + Duration::from_millis(750),
        })
    }

    /// Whether the text predictor should treat this write as navigation.
    pub(super) fn focus_written(&self, input: Input) -> bool {
        let mut pending = self.focus_preview.borrow_mut();
        if matches!(input, Input::Other | Input::Release(_)) {
            if let Some(p) = pending.as_mut() {
                // A matching release can precede the first draw of a click.
                p.outline = p.outline.take().filter(|o| {
                    matches!(input, Input::Release(m)
                    if o.target == m.token && o.press == Some(m.event.position))
                });
            }
            return false;
        }
        let shortcut = matches!(input, Input::Shortcut(_));
        *pending = self.next_focus(input, pending.take(), Instant::now());
        shortcut || pending.as_ref().is_some_and(|p| p.outline.is_some())
    }

    pub(super) fn reconcile_focus(&self) {
        let mut pending = self.focus_preview.borrow_mut();
        let Some(p) = pending.as_mut() else { return };
        let keep = self
            .state
            .navigation()
            .is_some_and(|nav| nav.active == p.tab)
            && self.focus_layout().as_ref() == Some(&p.layout)
            && p.counted.is_none_or(|n| self.state.handled_inputs() < n)
            && self.applied_focus().is_some_and(|focus| {
                if p.path.is_empty() {
                    return true;
                }
                // Use the earliest match. A repaint of A during A -> B -> A
                // cannot confirm the reversal until B has been observed.
                let Some(index) = p.path.iter().position(|&token| token == focus) else {
                    return false;
                };
                p.path.drain(..index);
                p.counted.is_some() || p.path.len() > 1
            });
        if !keep {
            *pending = None;
        } else if self.outline_blocked() {
            p.outline = None;
        }
    }

    pub(super) fn focus_expiry(&self) -> Option<Instant> {
        self.focus_preview.borrow().as_ref().map(|p| p.expires)
    }

    pub(super) fn hide_focus_outline(&self) {
        if let Some(p) = self.focus_preview.borrow_mut().as_mut() {
            p.outline = None;
        }
    }

    pub(super) fn focus_outline(&self, now: Instant) -> Option<RowScene> {
        self.focus_expiry()?;
        if self.outline_blocked() {
            self.hide_focus_outline();
            return None;
        }
        let pending = self.focus_preview.borrow();
        let p = pending.as_ref().filter(|p| now < p.expires)?;
        let outline = p.outline.as_ref()?;
        let (r, _) = p.layout.iter().find(|(_, g)| g.token == outline.target)?;
        // The wire cursor (including a scaled grid's cursor) belongs exclusively to
        // the applied focus. An inactive tile has no known cursor to project.
        let cell = self.cache.metrics();
        let x = (u32::from(r.x) * cell.width) as i32;
        let y = (u32::from(r.y) * cell.height) as i32;
        let w = u32::from(r.cols) * cell.width;
        let h = u32::from(r.rows) * cell.height;
        let thickness = (cell.width / 5).clamp(1, 3).min(w).min(h);
        let edge = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
            color: self.paints.beam_cursor(),
        };
        Some(RowScene {
            rects: vec![
                edge(x, y, w, thickness),
                edge(x, y + (h - thickness) as i32, w, thickness),
                edge(x, y, thickness, h),
                edge(x + (w - thickness) as i32, y, thickness, h),
            ],
            ..Default::default()
        })
    }
}

fn overlaps(a: PaneRect, b: PaneRect) -> bool {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    a.contains(x, y) && b.contains(x, y)
}
