//! Attachment-local status rows with one shared agent service subscription.
use crate::{
    bar_tips::cached_tip,
    status_render::{render, AgentCounts, StatusFrame, StatusSnapshot, WeeklyUsage},
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{collections::BTreeMap, time::Instant};
use yinz_plugin_sdk::{
    types::{
        data::{
            CopyDestination, EventType, KeyModifier, MessageToPlugin, ModeInfo, Mouse,
            PaneManifest, PipeSource, SessionInfo, TabInfo,
        },
        internal_ids::PluginId,
        json_bridge::{check_input, MAX_INPUT_BYTES},
        units::{FractionalSeconds, SignedUnixMillis},
    },
    Actor, Capabilities, Event, Host, PipeMessage, Plugin, PluginCommand, TypedReply,
};

#[derive(Default)]
struct View {
    mode: ModeInfo,
    tabs: Vec<TabInfo>,
    panes: PaneManifest,
    quota_key: Option<String>,
    frame: StatusFrame,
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

pub struct StatusBar {
    views: BTreeMap<(u32, Option<String>), View>,
    stream: Stream,
    copied: Option<CopyDestination>,
    failure: bool,
    classic: bool,
    tip: String,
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
            stream: Stream::default(),
            copied: None,
            failure: false,
            classic: false,
            tip: String::new(),
            now: Box::new(now),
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
        let changed = self.stream.counts != next.counts
            || self
                .views
                .values()
                .any(|v| v.usage(&self.stream) != v.usage(&next));
        self.stream = next;
        changed
    }

    fn discover(&mut self, sessions: &[SessionInfo], host: &mut Host<'_>) -> bool {
        let mut ids = sessions
            .iter()
            .filter(|s| s.is_current_session)
            .flat_map(|s| &s.plugins)
            .filter(|(_, p)| p.location == "yinz:agent-service")
            .map(|(id, _)| *id);
        let service = ids.next().filter(|_| ids.next().is_none());
        service != self.stream.service && self.reset(service, host)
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

impl View {
    fn focused_terminal(&self, host: &mut Host<'_>) -> Option<String> {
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
        (!pane.is_plugin()).then(|| pane.id.legacy_parts().0.to_string())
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
            Event::ModeUpdate(mut mode) => {
                if mode.keybinds.is_empty() {
                    mode.keybinds.clone_from(&self.mode.keybinds);
                }
                let changed = self.mode != mode;
                self.mode = mode;
                changed
            },
            Event::TabUpdate(tabs) => {
                let changed = self.tabs != tabs;
                let old = self.usage(stream);
                self.tabs = tabs;
                self.quota_key = self.focused_terminal(host);
                changed || old != self.usage(stream)
            },
            Event::PaneUpdate(panes) => {
                let old = self.usage(stream);
                self.panes = panes;
                self.quota_key = self.focused_terminal(host);
                old != self.usage(stream)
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
        pipe: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, config: BTreeMap<String, String>, host: &mut Host<'_>) {
        self.classic = config.get("classic").is_some_and(|s| s == "true");
        self.tip = cached_tip(host, |n| Utc::now().timestamp_subsec_nanos() as usize % n);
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
        if Some(id) != self.stream.service {
            return false;
        }
        match msg.name.as_str() {
            "agent_hello" => self.reset(Some(id), host),
            "agent_counts" => self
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
        // A late timeout must never recreate an unloaded or retired attachment.
        let view = if matches!(event, Event::Timer(_)) {
            let Some(view) = self.views.get_mut(&actor) else {
                return false;
            };
            view
        } else {
            self.views.entry(actor).or_default()
        };
        let clipboard_changed = match event {
            Event::CopyToClipboard(dest) => self.copied.replace(dest) != Some(dest),
            Event::SystemClipboardFailure => {
                !std::mem::replace(&mut self.failure, true) && self.copied.is_none()
            },
            Event::InputReceived => {
                self.copied.take().is_some() | std::mem::take(&mut self.failure)
            },
            _ => false,
        };
        view.update(event, &self.stream, wall, now, host) || clipboard_changed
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
        let usage = v.usage(&self.stream);
        if v.cols != cols {
            v.hover = (false, false);
        }
        v.cols = cols;
        v.frame = render(
            &StatusSnapshot {
                mode_info: &v.mode,
                tabs: &v.tabs,
                classic: self.classic,
                hint_revealed: v.until() > now,
                tip_name: &self.tip,
                counts: self.stream.counts,
                time: &v.time,
                date: &v.date,
                usage: usage.map(|u| u.0),
                usage_stale: usage.is_some_and(|u| u.1),
                copied: self.copied,
                clipboard_failure: self.failure,
                new_pane_hovered: v.hover.0,
                floating_hovered: v.hover.1,
            },
            rows,
            cols,
        );
        v.hover.0 &= v.frame.new_pane.is_some();
        v.hover.1 &= v.frame.floating.is_some();
        std::mem::take(&mut v.frame.rows).join("\n\r")
    }

    fn retire_client(&mut self, actor: Actor) {
        self.views.remove(&(actor.id, actor.generation));
    }

    fn unload(&mut self, _: &mut Host<'_>) {
        self.views.clear();
        self.copied = None;
        self.failure = false;
        self.stream = Stream::default();
    }
}

#[cfg(test)]
#[path = "unit/status_bar.rs"]
mod tests;
