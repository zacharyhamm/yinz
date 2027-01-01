//! Attachment-local status rows with one shared agent service subscription.
use crate::{
    bar_tips::cached_tip,
    status_render::{render, AgentCounts, StatusFrame, StatusSnapshot, WeeklyUsage},
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{collections::BTreeMap, time::Instant};
use yinz_plugin_sdk::{
    palette::{self, Message, Reply},
    types::{
        agent::{AgentState, SessionUsage},
        data::{
            CopyDestination, EventType, KeyModifier, MessageToPlugin, ModeInfo, Mouse, PaneId,
            PaneManifest, PipeSource, SessionInfo, TabInfo,
        },
        internal_ids::PluginId,
        json_bridge::{check_input, MAX_INPUT_BYTES},
        units::{FractionalSeconds, SignedUnixMillis},
    },
    Actor, Capabilities, Event, Host, Json, PipeMessage, Plugin, PluginCommand, StatusSegmentView,
    TypedReply,
};

#[derive(Default)]
struct View {
    mode: ModeInfo,
    tabs: Vec<TabInfo>,
    panes: PaneManifest,
    quota_key: Option<String>,
    session_usage: Option<SessionUsage>,
    frame: StatusFrame,
    segments: Vec<StatusSegmentView>,
    rows: usize,
    cols: usize,
    hover: (bool, bool),
    alt_until: u64,
    hover_until: u64,
    pending: Vec<u64>,
    hour: Option<i64>,
    offset: i32,
    time: String,
    date: String,
}

#[derive(Default)]
struct Stream {
    service: Option<PluginId>,
    seq: u64,
    counts: AgentCounts,
    body: Value,
}

#[derive(Default)]
struct Shared {
    stream: Stream,
    copied: Option<CopyDestination>,
    failure: bool,
    classic: bool,
    tip: String,
}

pub struct StatusBar {
    views: BTreeMap<(u32, Option<String>), View>,
    shared: Shared,
    providers: Vec<String>,
    now: Box<dyn Fn() -> (i64, u64)>,
}

impl Default for StatusBar {
    fn default() -> Self {
        let start = Instant::now();
        Self::with_clock(move || {
            (
                Utc::now().timestamp_millis(),
                start.elapsed().as_millis() as u64,
            )
        })
    }
}

impl StatusBar {
    /// Wall time since the Unix epoch and monotonic elapsed time, in milliseconds.
    pub fn with_clock(now: impl Fn() -> (i64, u64) + 'static) -> Self {
        Self {
            views: BTreeMap::new(),
            shared: Shared::default(),
            providers: Vec::new(),
            now: Box::new(now),
        }
    }

    fn sync_providers(&mut self, host: &mut Host<'_>) {
        let needed = self
            .views
            .values()
            .map(|v| v.frame.segment_actions.len())
            .max()
            .unwrap_or_default()
            .div_ceil(ACTIONS_PER_PROVIDER);
        while self.providers.len() < needed {
            let id = format!("status-bar-{}", self.providers.len());
            if let Err(error) = host.palette_register(&id, "Status bar", &id, true) {
                host.log(&error.to_string());
                return;
            }
            self.providers.push(id);
        }
        while self.providers.len() > needed {
            if let Err(error) = host.palette_unregister(&self.providers[self.providers.len() - 1]) {
                host.log(&error.to_string());
                return;
            }
            self.providers.pop();
        }
    }

    fn reset(&mut self, service: Option<PluginId>, host: &mut Host<'_>) -> bool {
        if let Some(id) = service {
            send(
                host,
                PluginCommand::MessageToPlugin(
                    MessageToPlugin::new("agent_counts_subscribe").with_destination_plugin_id(id),
                ),
            );
        }
        self.replace(Stream {
            service,
            ..Default::default()
        })
    }

    fn replace(&mut self, next: Stream) -> bool {
        let changed = self.shared.stream.counts != next.counts
            || self
                .views
                .values()
                .any(|v| v.usage(&self.shared.stream) != v.usage(&next));
        self.shared.stream = next;
        changed && self.shared_changed((self.now)().1)
    }

    fn shared_changed(&mut self, now: u64) -> bool {
        let mut redraw = self.views.is_empty();
        for view in self.views.values_mut() {
            redraw |= view.segments.is_empty() || view.refresh(&self.shared, now);
        }
        redraw
    }

    fn discover(&mut self, sessions: &[SessionInfo], host: &mut Host<'_>) -> bool {
        let mut ids = sessions
            .iter()
            .filter(|s| s.is_current_session)
            .flat_map(|s| &s.plugins)
            .filter(|(_, p)| p.location == "yinz:agent-service")
            .map(|(id, _)| *id);
        let service = ids.next().filter(|_| ids.next().is_none());
        service != self.shared.stream.service && self.reset(service, host)
    }
}

impl Stream {
    fn accept(&self, message: &PipeMessage) -> Option<Self> {
        let seq = message.args.get("seq")?.parse::<u64>().ok()?;
        let payload = message.payload.as_ref()?;
        if seq <= self.seq || payload.len() > MAX_INPUT_BYTES {
            return None;
        }
        check_input(&serde_json::to_value(message).ok()?).ok()?;
        let body: Value = serde_json::from_str(payload).ok()?;
        check_input(&body).ok()?;
        for key in ["total", "held", "exited", "unknown"] {
            body[key].as_u64()?;
        }
        let counts = AgentCounts {
            busy: body["busy"].as_u64()?.try_into().ok()?,
            waiting: body["waiting"].as_u64()?.try_into().ok()?,
            idle: body["idle"].as_u64()?.try_into().ok()?,
        };
        Some(Self {
            service: self.service,
            seq,
            counts,
            body,
        })
    }
}

fn send(host: &mut Host<'_>, command: PluginCommand) {
    if let Err(error) = host.command(command) {
        host.log(&error.to_string());
    }
}

// The palette accepts at most 100 actions per reply. A wide bar can
// accommodate more than that across multiple publishers.
const ACTIONS_PER_PROVIDER: usize = 100;

impl View {
    fn actions(&self) -> impl Iterator<Item = (&std::ops::Range<usize>, &str, &str)> {
        self.frame
            .segment_actions
            .iter()
            .filter_map(|(range, index)| {
                let segment = self.segments.get(*index)?;
                Some((range, segment.text.as_str(), segment.handle.as_deref()?))
            })
    }

    // Inactive tabs can retain their last frame. Match the palette's tab and
    // this particular bar's pane before offering or executing its actions.
    fn in_tab(&self, tab_id: u64, plugin: PluginId) -> bool {
        self.tabs.iter().any(|tab| {
            tab.active
                && tab.tab_id.get() as u64 == tab_id
                && self.panes.panes.get(&tab.position).is_some_and(|panes| {
                    panes
                        .iter()
                        .any(|p| p.id == PaneId::Plugin(plugin) && !p.focus.is_suppressed)
                })
        })
    }

    // Keep hit testing in sync even if the host batches several updates
    // before the next render. Never route a click through obsolete indices.
    fn refresh(&mut self, bar: &Shared, now: u64) -> bool {
        let next = self.layout(bar, now);
        if next.rows == self.frame.rows {
            self.frame.segment_actions = next.segment_actions;
            false
        } else {
            self.frame.segment_actions.clear();
            true
        }
    }

    fn layout(&self, bar: &Shared, now: u64) -> StatusFrame {
        let usage = self.usage(&bar.stream);
        render(
            &StatusSnapshot {
                mode_info: &self.mode,
                tabs: &self.tabs,
                segments: &self.segments,
                classic: bar.classic,
                hint_revealed: self.until() > now,
                tip_name: &bar.tip,
                counts: bar.stream.counts,
                time: &self.time,
                date: &self.date,
                session_usage: self.session_usage.as_ref(),
                usage: usage.map(|u| u.0),
                usage_stale: usage.is_some_and(|u| u.1),
                copied: bar.copied,
                clipboard_failure: bar.failure,
                new_pane_hovered: self.hover.0,
                floating_hovered: self.hover.1,
            },
            self.rows,
            self.cols,
        )
    }

    fn focused_terminal(
        &self,
        host: &mut Host<'_>,
    ) -> Option<&yinz_plugin_sdk::types::data::PaneInfo> {
        let tab = self.tabs.iter().find(|tab| tab.active)?;
        let mut candidates = self.panes.panes.get(&tab.position)?.iter().filter(|p| {
            p.focus.is_focused
                && p.focus.is_floating == tab.are_floating_panes_visible
                && (!p.focus.is_suppressed || p.focus.is_stack_list_member)
        });
        // The manifest marks the union of all clients' focused panes.
        let first = candidates.next()?;
        let pane = if let Some(second) = candidates.next() {
            let focused = host
                .call(PluginCommand::GetFocusedPaneInfo, |reply| match reply {
                    TypedReply::FocusedPaneInfo(info)
                        if info.tab_id as usize == tab.tab_id.get() =>
                    {
                        Some(info.pane_id)
                    },
                    _ => None,
                })
                .ok()?;
            [first, second]
                .into_iter()
                .chain(candidates)
                .find(|p| p.id == focused)?
        } else {
            first
        };
        (!pane.is_plugin()).then_some(pane)
    }

    fn update_focus(&mut self, host: &mut Host<'_>) -> bool {
        let pane = self.focused_terminal(host);
        let key = pane.map(|pane| pane.id.legacy_parts().0.to_string());
        let usage = pane.and_then(|pane| {
            let process = &pane.process;
            if process.exited
                || process.is_held
                || process.agent.as_ref()?.state == AgentState::Exited
            {
                return None;
            }
            process.session_usage.clone()
        });
        let changed = self.session_usage != usage;
        self.session_usage = usage;
        self.quota_key = key;
        changed
    }

    fn usage(&self, stream: &Stream) -> Option<(WeeklyUsage, bool)> {
        let key = self.quota_key.as_deref()?;
        let raw = stream.body["weekly_remaining_by_pane"].get(key)?;
        if raw.is_null() {
            return Some((WeeklyUsage::Unknown, false));
        }
        let percent = raw.as_f64()?;
        (percent.fract() == 0. && (0. ..=100.).contains(&percent)).then(|| {
            (
                WeeklyUsage::Percent(percent as u8),
                stream.body["weekly_stale_by_pane"][key] == true,
            )
        })
    }

    fn clock(&mut self, wall: i64, host: &mut Host<'_>) -> bool {
        let hour = wall.div_euclid(3600000);
        if self.hour != Some(hour) {
            self.hour = Some(hour);
            self.offset = host
                .call(
                    PluginCommand::GetLocalUtcOffset {
                        epoch_ms: SignedUnixMillis::new(wall),
                        client_id: None,
                        timezone: None,
                    },
                    |reply| match reply {
                        TypedReply::NullableSigned(offset) => Some(offset.unwrap_or_default()),
                        _ => None,
                    },
                )
                .unwrap_or_default();
        }
        let Some(date) = DateTime::from_timestamp_millis(wall + i64::from(self.offset) * 1000)
        else {
            return false;
        };
        let time = date.format("%H:%M").to_string();
        let date = date.format("%a %-d %b").to_string();
        let changed = self.time != time || self.date != date;
        self.time = time;
        self.date = date;
        changed
    }

    fn until(&self) -> u64 {
        self.alt_until.max(self.hover_until)
    }

    fn arm(&mut self, wall: i64, now: u64, host: &mut Host<'_>) {
        let mut delay = 60000 - wall.rem_euclid(60000) as u64;
        if self.until() > now {
            delay = delay.min(self.until() - now);
        }
        let deadline = now + delay;
        // Host timeouts cannot be cancelled. Only insert deadlines before the next callback.
        if self.pending.last().is_none_or(|at| deadline < *at) {
            let timeout = PluginCommand::SetTimeout(FractionalSeconds::new(delay as f64 / 1000.));
            match host.command(timeout) {
                Ok(_) => self.pending.push(deadline),
                Err(error) => host.log(&error.to_string()),
            }
        }
    }

    fn update(
        &mut self,
        event: Event,
        stream: &Stream,
        wall: i64,
        now: u64,
        host: &mut Host<'_>,
    ) -> bool {
        let revealed = self.until() != 0;
        let schedule = self.pending.is_empty()
            || matches!(
                event,
                Event::Timer(_)
                    | Event::ModifiersHeld { .. }
                    | Event::Mouse(Mouse::Hover(..) | Mouse::LeftClick(..))
            );
        if self.alt_until <= now {
            self.alt_until = 0
        }
        if self.hover_until <= now {
            self.hover_until = 0
        }
        let changed = match event {
            Event::InitialKeybinds(keys) => {
                let changed = self.mode.keybinds != keys;
                self.mode.keybinds = keys;
                changed
            },
            Event::ModeUpdate(mode) => crate::common_ui::update_mode(&mut self.mode, mode),
            Event::TabUpdate(tabs) => {
                let changed = self.tabs != tabs;
                let old = self.usage(stream);
                self.tabs = tabs;
                self.update_focus(host) || changed || old != self.usage(stream)
            },
            Event::PaneUpdate(panes) => {
                let old = self.usage(stream);
                self.panes = panes;
                self.update_focus(host) || old != self.usage(stream)
            },
            Event::ModifiersHeld { modifiers, is_live } => {
                if modifiers.contains(&KeyModifier::Alt) {
                    self.alt_until = self.alt_until.max(now + if is_live { 30000 } else { 3000 });
                } else if is_live {
                    self.alt_until = 0;
                }
                false
            },
            Event::Mouse(mouse @ (Mouse::Hover(row, col) | Mouse::LeftClick(row, col))) => {
                // Moving onto a button must not replace it with shortcuts
                // before the click arrives.
                let action = self
                    .actions()
                    .find(|(range, _, _)| row == 0 && range.contains(&col));
                if let Some((_, _, handle)) = action {
                    if matches!(mouse, Mouse::LeftClick(..))
                        && let Err(error) = host.activate_status_segment(handle)
                    {
                        host.log(&error.to_string());
                    }
                    let previous = std::mem::take(&mut self.hover);
                    return previous != (false, false) || revealed != (self.until() > now);
                }
                self.hover_until = if col < self.cols { now + 30000 } else { 0 };
                let pane = row == 0
                    && self
                        .frame
                        .new_pane
                        .as_ref()
                        .is_some_and(|r| r.contains(&col));
                let floating = row == 0
                    && self
                        .frame
                        .floating
                        .as_ref()
                        .is_some_and(|r| r.contains(&col));
                if matches!(mouse, Mouse::LeftClick(..)) {
                    if pane {
                        send(host, PluginCommand::NewPane)
                    } else if floating {
                        send(host, PluginCommand::ToggleFloatingPanes { tab_id: None })
                    }
                    false
                } else {
                    std::mem::replace(&mut self.hover, (pane, floating)) != (pane, floating)
                }
            },
            Event::Timer(_) => {
                self.pending.pop();
                self.clock(wall, host)
            },
            _ => false,
        };
        if self.hour.is_none() {
            self.clock(wall, host);
        }
        if schedule {
            self.arm(wall, now, host);
        }
        changed || revealed != (self.until() > now)
    }
}

impl Plugin for StatusBar {
    const CAPABILITIES: Capabilities = Capabilities {
        render: true,
        palette: true,
        pipe: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, config: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.shared.classic = config.get("classic").is_some_and(|s| s == "true");
        self.shared.tip = cached_tip(host, |n| Utc::now().timestamp_subsec_nanos() as usize % n);
        send(host, PluginCommand::SetSelectable(false));
        let (wall, now) = (self.now)();
        let v = self
            .views
            .entry((host.actor().id, host.actor().generation.clone()))
            .or_default();
        v.clock(wall, host);
        v.arm(wall, now, host);
        use EventType::*;
        send(
            host,
            PluginCommand::Subscribe(
                [
                    Timer,
                    ModifiersHeld,
                    ModeUpdate,
                    TabUpdate,
                    PaneUpdate,
                    SessionUpdate,
                    CopyToClipboard,
                    InputReceived,
                    SystemClipboardFailure,
                    InitialKeybinds,
                    Mouse,
                ]
                .into(),
            ),
        );
        if let Err(error) = host.subscribe_status_segments() {
            host.log(&error.to_string());
        }
        if let Ok(sessions) = host.call(PluginCommand::GetSessionList, |r| match r {
            TypedReply::SessionList(s) => Some(s.live_sessions),
            _ => None,
        }) {
            self.discover(&sessions, host);
        }
    }

    fn pipe(&mut self, msg: PipeMessage, host: &mut Host<'_>) -> bool {
        let PipeSource::Plugin(id) = msg.source else {
            return false;
        };
        if Some(id) != self.shared.stream.service {
            return false;
        }
        match msg.name.as_str() {
            "agent_hello" => self.reset(Some(id), host),
            "agent_counts" => self
                .shared
                .stream
                .accept(&msg)
                .is_some_and(|next| self.replace(next)),
            _ => false,
        }
    }

    fn update(&mut self, event: Event, host: &mut Host<'_>) -> bool {
        if let Event::SessionUpdate(sessions, _) = event {
            return self.discover(&sessions, host);
        }
        let (wall, now) = (self.now)();
        let actor = (host.actor().id, host.actor().generation.clone());
        // Late timers and clicks must never recreate a retired attachment.
        let view = if matches!(event, Event::Timer(_) | Event::Mouse(_)) {
            let Some(view) = self.views.get_mut(&actor) else {
                return false;
            };
            view
        } else {
            self.views.entry(actor).or_default()
        };
        if let Event::StatusSegments(segments) = event {
            if view.segments == segments {
                return false;
            }
            view.segments = segments;
            return view.refresh(&self.shared, now);
        }
        let clipboard_changed = match event {
            Event::CopyToClipboard(dest) => self.shared.copied.replace(dest) != Some(dest),
            Event::SystemClipboardFailure => {
                !std::mem::replace(&mut self.shared.failure, true) && self.shared.copied.is_none()
            },
            Event::InputReceived => {
                self.shared.copied.take().is_some() | std::mem::take(&mut self.shared.failure)
            },
            _ => false,
        };
        let changed = view.update(event, &self.shared.stream, wall, now, host);
        if clipboard_changed {
            self.shared_changed(now)
        } else {
            changed && (view.segments.is_empty() || view.refresh(&self.shared, now))
        }
    }

    fn render(&mut self, rows: usize, cols: usize, host: &mut Host<'_>) -> String {
        let v = self
            .views
            .entry((host.actor().id, host.actor().generation.clone()))
            .or_default();
        let (wall, now) = (self.now)();
        if v.hour.is_none() {
            v.clock(wall, host);
            v.arm(wall, now, host);
        }
        if v.cols != cols {
            v.hover = (false, false);
        }
        v.rows = rows;
        v.cols = cols;
        let frame = v.layout(&self.shared, now);
        let output = frame.rows.join("\n\r");
        v.hover.0 &= frame.new_pane.is_some();
        v.hover.1 &= frame.floating.is_some();
        v.frame = frame;
        self.sync_providers(host);
        output
    }

    fn palette(&mut self, message: Json, host: &mut Host<'_>) {
        let Some(message) = palette::decode(message, host) else {
            return;
        };
        let actor = host.actor();
        let view = self.views.get(&(actor.id, actor.generation.clone()));
        let actions = |context: &palette::Context, scope: &palette::Scope| {
            let page = self
                .providers
                .iter()
                .position(|id| id == &scope.registration);
            view.filter(|v| {
                context.client_id == actor.id
                    && v.in_tab(context.tab_id, PluginId::new(host.context().plugin.id))
            })
            .zip(page)
            .into_iter()
            .flat_map(|(view, page)| {
                view.actions()
                    .skip(page * ACTIONS_PER_PROVIDER)
                    .take(ACTIONS_PER_PROVIDER)
            })
        };
        let (scope, result) = match message {
            Message::Discover { scope, context, .. } => {
                let actions = actions(&context, &scope)
                    .map(|(range, label, handle)| palette::Action {
                        id: range.start.to_string(),
                        label: format!("Status bar: {}", palette::escape_literal(label)),
                        handle: handle.to_owned(),
                        description: String::new(),
                        aliases: vec![],
                        cells: None,
                        status: false,
                        resolves: None,
                    })
                    .collect();
                (scope, Ok(Reply::Actions { actions }))
            },
            Message::Execute {
                scope,
                context,
                handle,
                ..
            } => {
                let result = if actions(&context, &scope).any(|(_, _, current)| current == handle) {
                    host.activate_status_segment(&handle)
                        .map(|()| Reply::Close)
                        .map_err(|error| error.into_user().to_string())
                } else {
                    Err("This status action is no longer available".into())
                };
                (scope, result)
            },
            _ => return,
        };
        if let Err(error) = host.palette_reply(scope, result) {
            host.log(&error.to_string());
        }
    }

    fn retire_client(&mut self, actor: Actor) {
        self.views.remove(&(actor.id, actor.generation));
    }

    fn unload(&mut self, _: &mut Host<'_>) {
        self.views.clear();
        self.providers.clear();
        self.shared = Shared::default();
    }
}

#[cfg(test)]
#[path = "unit/status_bar.rs"]
mod tests;
