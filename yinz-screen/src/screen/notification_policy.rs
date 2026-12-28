//! Asynchronous session notification policy. Only this queue commits delivery and history.
use super::{Notification, NotificationClick, NotificationRecord, Screen};
use crate::{
    background_jobs::BackgroundJob,
    notifications::NotificationProtocol,
    panes::PaneId,
    plugins::{PluginInstanceId, PluginInstruction},
    route::NotificationEnd,
    ClientId, ServerInstruction,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use yinz_bus::server_instruction::MAX_PENDING_NOTIFICATIONS;
use yinz_host_protocol::notifications::{
    namespace_notification_id, parse_osc99_metadata, split_osc99_payload, Osc99PayloadType,
    PendingNotification,
};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::{
    Event, NotificationData, NotificationDecision, NotificationDelivery, NotificationInfo,
    NotificationResolution, NotificationSource,
};
use yinz_types::internal_ids::{NotificationId, PluginId, TerminalId};
use yinz_types::notifications::MAX_NOTIFICATION_REPLACEMENT_BYTES;
use yinz_types::units::UnixMillis;

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_ASSEMBLY: usize = 64 * 1024;
/// The policy's time to decide, from when the host hands it the request.
const POLICY_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a request waits for the policy to receive it, while the policy loads or is busy.
const POLICY_DELIVERY_TIMEOUT: Duration = Duration::from_secs(15);
/// Resolution reason for Claude's idle reminder, suppressed before policy.
const CLAUDE_IDLE_REMINDER: &str = "claude_idle_reminder";

#[derive(Default)]
pub(super) struct NotificationPolicy {
    plugin: Option<PluginId>,
    available: bool,
    unavailable_reason: Option<String>,
    pending: VecDeque<Pending>,
    assemblies: HashMap<(TerminalId, String), Assembly>,
    next_assembly: u64,
}

#[derive(Default)]
struct Assembly {
    chunks: Vec<PendingNotification>,
    bytes: usize,
    sequence: u64,
    bypass: Option<String>,
}

/// A notification committed before any client was ever connected.
pub(super) struct Held {
    id: NotificationId,
    /// When the session stops holding it. `None` for one with toast delivery, which waits for as
    /// long as it takes. Desktop delivery is the default for all that programs and agents send,
    /// and a session can run for hours before its first client, so that client is shown only
    /// what would still be on screen if it had been there.
    until: Option<Instant>,
}

struct Pending {
    original: NotificationData,
    desktop: Vec<PendingNotification>,
    osc99_identity: Option<(String, bool)>,
    on_click: Option<NotificationClick>,
    _completion: Option<NotificationEnd>,
    policy: Option<PluginId>,
    instance: Option<PluginInstanceId>,
    deadline: Instant,
    decision: Option<NotificationDecision>,
    fallback: Option<String>,
}

impl Pending {
    fn bytes(&self) -> usize {
        self.original.title.len()
            + self.original.body.len()
            + self.desktop.iter().map(raw_bytes).sum::<usize>()
    }
    fn fallback(&mut self, reason: &str) {
        // A screen-side suppression (application closed, Claude idle reminder) stands.
        if !(matches!(self.decision, Some(NotificationDecision::Suppress))
            && self.fallback.is_some())
        {
            self.decision = Some(NotificationDecision::Pass);
            self.fallback = Some(reason.into());
        }
    }
}

fn raw_bytes(notification: &PendingNotification) -> usize {
    match notification {
        PendingNotification::Osc99 {
            payload,
            terminator,
            ..
        } => payload.len() + terminator.len(),
        _ => {
            let (title, body) = notification.title_and_body();
            title.len() + body.len()
        },
    }
}

impl Screen {
    pub(super) fn set_notification_policy(
        &mut self,
        plugin: Option<PluginId>,
        reason: Option<String>,
    ) -> Result<()> {
        self.notices.notification_policy.reconfigure(plugin, reason);
        self.release_notification_assemblies("policy_reconfigured");
        self.commit_notifications()
    }

    pub(super) fn notification_policy_unavailable(
        &mut self,
        plugin: PluginId,
        reason: String,
        disable: bool,
    ) -> Result<()> {
        if !self
            .notices
            .notification_policy
            .unavailable(plugin, &reason, disable)
        {
            return Ok(());
        }
        self.release_notification_assemblies(&reason);
        self.commit_notifications()
    }

    fn release_notification_assemblies(&mut self, reason: &str) {
        for (pane, chunks) in self.notices.notification_policy.release_assemblies(reason) {
            self.deliver_desktop_notifications(chunks, pane);
        }
    }

    pub(super) fn resolve_notification(
        &mut self,
        id: NotificationId,
        decision: NotificationDecision,
        plugin: PluginId,
        instance: PluginInstanceId,
    ) -> Result<()> {
        if self
            .notices
            .notification_policy
            .resolve(id, decision, plugin, instance)
        {
            self.commit_notifications()?;
        }
        Ok(())
    }

    pub(super) fn expire_notification_requests(&mut self, now: Instant) -> Result<()> {
        self.notices.notification_policy.expire(now);
        self.commit_notifications()
    }

    pub(super) fn receive_toast(
        &mut self,
        text: String,
        pane: Option<PaneId>,
        click: Option<NotificationClick>,
        plugin: Option<PluginId>,
        completion: Option<NotificationEnd>,
    ) -> Result<()> {
        let original = self.notices.notification_data(
            NotificationSource::Toast,
            pane,
            plugin,
            String::new(),
            text,
        );
        self.queue_notification(original, vec![], None, click, completion, None, None)
    }

    fn queue_notification(
        &mut self,
        original: NotificationData,
        desktop: Vec<PendingNotification>,
        osc99_identity: Option<(String, bool)>,
        on_click: Option<NotificationClick>,
        completion: Option<NotificationEnd>,
        fallback: Option<String>,
        suppress: Option<String>,
    ) -> Result<()> {
        self.core
            .bus
            .senders
            .send_to_plugin(PluginInstruction::Update(vec![(
                None,
                None,
                Event::NotificationReceived(original.clone()),
            )]))
            .context("publish notification arrival")?;
        let mut pending = self.notices.notification_policy.prepare(
            original,
            desktop,
            osc99_identity,
            on_click,
            completion,
            fallback,
        );
        if let Some(reason) = suppress {
            // Decided before policy: the plugin is not asked and overflow cannot pass it.
            pending.decision = Some(NotificationDecision::Suppress);
            pending.fallback = Some(reason);
        }
        if self
            .notices
            .notification_policy
            .flush_overflow(&mut pending)
        {
            self.commit_notifications()?;
        }
        self.notices
            .notification_policy
            .enqueue(pending, &self.core.bus.senders)?;
        self.commit_notifications()
    }

    pub(super) fn forward_desktop_notifications(
        &mut self,
        notifications: Vec<PendingNotification>,
        pane: TerminalId,
    ) {
        self.receive_desktop_notifications(notifications, pane)
            .context("process desktop notifications")
            .non_fatal();
    }

    pub(super) fn receive_desktop_notifications(
        &mut self,
        notifications: Vec<PendingNotification>,
        pane: TerminalId,
    ) -> Result<()> {
        for notification in notifications {
            // Agent state is derived from original content, before policy changes.
            let (title, body) = notification.title_and_body();
            yinz_agent_control::providers::codex::plan_prompt(&self.core, &title, &body, pane)
                .and_then(|report| {
                    if let Some(report) = report {
                        super::agent_reports::apply_queued_agent_report(
                            self,
                            &report,
                            Instant::now(),
                        )?;
                    }
                    Ok(())
                })
                .context("report Codex plan prompt")
                .non_fatal();
            let claude_idle = yinz_agent_control::providers::claude_idle::idle_reminder(
                &self.core, &title, &body, pane,
            );
            let source = match &notification {
                PendingNotification::Osc9 { .. } => NotificationSource::Osc9,
                PendingNotification::Osc777 { .. } => NotificationSource::Osc777,
                PendingNotification::Osc99 { .. } => NotificationSource::Osc99,
            };
            let mut chunks = vec![];
            let mut osc99_identity = None;
            let mut fallback = None;
            if let PendingNotification::Osc99 {
                payload,
                display,
                wants_report,
                terminator,
            } = &notification
            {
                let (metadata, _) = split_osc99_payload(payload);
                let metadata = parse_osc99_metadata(metadata);
                let id = metadata.get("i").copied().unwrap_or_default().to_owned();
                let key = (pane, id.clone());
                let kind = metadata
                    .get("p")
                    .map(|p| Osc99PayloadType::from_metadata_value(p))
                    .unwrap_or(Osc99PayloadType::Title);
                if kind.is_control_request() {
                    if kind == Osc99PayloadType::Close {
                        self.notices.notification_policy.assemblies.remove(&key);
                        for pending in &mut self.notices.notification_policy.pending {
                            if pending.original.pane_id == Some(PaneId::Terminal(pane))
                                && pending
                                    .osc99_identity
                                    .as_ref()
                                    .is_some_and(|(pending_id, _)| pending_id == &id)
                            {
                                pending.decision = Some(NotificationDecision::Suppress);
                                pending.fallback = Some("application_closed".into());
                            }
                        }
                        self.commit_notifications()?;
                    }
                    self.deliver_desktop_notifications(vec![notification], pane);
                    continue;
                }
                let is_done = metadata.get("d").copied().unwrap_or("1") != "0";
                // Bound raw assemblies and bypass markers in both policy states.
                // Existing IDs must keep their markers until completion or cleanup.
                if (self.notices.notification_policy.available || !is_done)
                    && !self
                        .notices
                        .notification_policy
                        .assemblies
                        .contains_key(&key)
                    && self
                        .notices
                        .notification_policy
                        .assemblies
                        .keys()
                        .filter(|(p, _)| *p == pane)
                        .count()
                        >= 512
                {
                    let oldest = self
                        .notices
                        .notification_policy
                        .assemblies
                        .iter()
                        .filter(|((p, _), a)| *p == pane && a.bypass.is_some())
                        .min_by_key(|(_, a)| a.sequence)
                        .map(|(key, _)| key.clone());
                    if let Some(oldest) = oldest {
                        self.notices.notification_policy.assemblies.remove(&oldest);
                    }
                }
                if !self.notices.notification_policy.available {
                    if !is_done {
                        self.notices.notification_policy.next_assembly += 1;
                        let sequence = self.notices.notification_policy.next_assembly;
                        let reason = self
                            .notices
                            .notification_policy
                            .unavailable_reason
                            .clone()
                            .unwrap_or_else(|| "policy_unavailable".into());
                        self.notices
                            .notification_policy
                            .assemblies
                            .entry(key.clone())
                            .or_insert_with(|| Assembly {
                                sequence,
                                bypass: Some(reason),
                                ..Default::default()
                            });
                    }
                    if is_done && display.is_some() {
                        // Publish the complete arrival before sending its final display chunk.
                        chunks.push(notification.clone());
                    } else {
                        self.deliver_desktop_notifications(vec![notification.clone()], pane);
                    }
                    if is_done {
                        fallback = self
                            .notices
                            .notification_policy
                            .assemblies
                            .remove(&key)
                            .and_then(|assembly| assembly.bypass);
                    }
                } else {
                    // Match the grid's existing 256-ID bound per pane.
                    if !self
                        .notices
                        .notification_policy
                        .assemblies
                        .contains_key(&key)
                        && self
                            .notices
                            .notification_policy
                            .assemblies
                            .iter()
                            .filter(|((p, _), assembly)| *p == pane && assembly.bypass.is_none())
                            .count()
                            >= 256
                    {
                        let oldest = self
                            .notices
                            .notification_policy
                            .assemblies
                            .iter()
                            .filter(|((p, _), assembly)| *p == pane && assembly.bypass.is_none())
                            .min_by_key(|(_, a)| a.sequence)
                            .map(|(k, _)| k.clone());
                        if let Some(oldest) = oldest
                            && let Some(assembly) =
                                self.notices.notification_policy.assemblies.get_mut(&oldest)
                        {
                            assembly.bypass = Some("assembly_overflow".into());
                            assembly.bytes = 0;
                            let chunks = std::mem::take(&mut assembly.chunks);
                            self.deliver_desktop_notifications(chunks, pane);
                        }
                    }
                    let total_bytes = self
                        .notices
                        .notification_policy
                        .pending
                        .iter()
                        .map(Pending::bytes)
                        .sum::<usize>()
                        + self
                            .notices
                            .notification_policy
                            .assemblies
                            .values()
                            .map(|a| a.bytes)
                            .sum::<usize>();
                    self.notices.notification_policy.next_assembly += 1;
                    let sequence = self.notices.notification_policy.next_assembly;
                    let assembly = self
                        .notices
                        .notification_policy
                        .assemblies
                        .entry(key.clone())
                        .or_insert_with(|| Assembly {
                            sequence,
                            ..Default::default()
                        });
                    // A Claude idle reminder is identified only by its completing chunk,
                    // which must not reach the host even when the rest bypassed the policy.
                    if let Some(reason) = &assembly.bypass {
                        fallback = Some(reason.clone());
                        if !claude_idle {
                            self.deliver_desktop_notifications(vec![notification.clone()], pane);
                        }
                    } else {
                        assembly.bytes += raw_bytes(&notification);
                        assembly.chunks.push(notification.clone());
                        if assembly.bytes > MAX_ASSEMBLY
                            || total_bytes.saturating_add(raw_bytes(&notification)) > MAX_BYTES
                        {
                            assembly.bypass = Some("assembly_overflow".into());
                            assembly.bytes = 0;
                            let mut raw = std::mem::take(&mut assembly.chunks);
                            if claude_idle {
                                raw.pop();
                            }
                            self.deliver_desktop_notifications(raw, pane);
                            fallback = Some("assembly_overflow".into());
                        }
                    }
                    if is_done
                        && let Some(assembly) =
                            self.notices.notification_policy.assemblies.remove(&key)
                    {
                        chunks = assembly.chunks;
                        fallback = assembly.bypass.or(fallback);
                    }
                }
                if !is_done {
                    continue;
                }
                if display.is_none() {
                    // Non-display payloads (for example an icon with no title/body) retain
                    // their existing host protocol behavior.
                    self.deliver_desktop_notifications(chunks, pane);
                    continue;
                }
                if claude_idle && fallback.is_some() && !id.is_empty() {
                    // Bypassed chunks already reached the host; discard what it assembled.
                    // The report flag is part of the namespaced ID the host saw.
                    // Claude ends the reminder with an empty `d=1:a=focus` chunk, which is
                    // forwarded raw because it shows nothing. kitty drops an unfinished
                    // notification on a close, so that chunk has no title left to complete;
                    // without the close it would show a title-only "Claude Code".
                    self.deliver_desktop_notifications(
                        vec![PendingNotification::Osc99 {
                            payload: format!("i={id}:p=close;"),
                            terminator: terminator.clone(),
                            wants_report: *wants_report,
                            display: None,
                        }],
                        pane,
                    );
                }
                osc99_identity = Some((id, *wants_report));
            } else {
                chunks.push(notification);
            }
            let original = self.notices.notification_data(
                source,
                Some(PaneId::Terminal(pane)),
                None,
                title,
                body,
            );
            self.queue_notification(
                original,
                chunks,
                osc99_identity,
                None,
                None,
                fallback,
                claude_idle.then(|| CLAUDE_IDLE_REMINDER.into()),
            )?;
        }
        Ok(())
    }

    fn deliver_policy_desktop(&mut self, outcome: &NotificationResolution) {
        let clients: std::collections::HashSet<_> = self
            .core
            .connected_clients
            .borrow()
            .iter()
            .copied()
            .collect();
        if clients.is_empty() {
            return;
        }
        let mut output = std::collections::HashMap::new();
        let title = yinz_types::text::clean_string_from_control_and_linebreak(&outcome.title);
        let body = yinz_types::text::clean_string_from_control_and_linebreak(&outcome.body);
        for client in clients {
            let protocol = self.notification_protocol_for_client(&client);
            let raw = if protocol == NotificationProtocol::Osc99 {
                Some(format!("\u{1b}]99;i=yinz-notification-{}:a=report:p=title:d=0;{}\u{7}\u{1b}]99;i=yinz-notification-{}:a=report:p=body:d=1;{}\u{7}", outcome.original.id, title, outcome.original.id, body))
            } else {
                protocol.render(&title, &body)
            };
            if let Some(raw) = raw {
                output.insert(client, raw);
            }
        }
        if !output.is_empty() {
            self.core
                .bus
                .senders
                .send_to_server(ServerInstruction::DesktopNotification(output))
                .context("deliver policy desktop notification")
                .non_fatal();
        }
    }

    pub(super) fn activate_policy_desktop(&mut self, raw: &[u8], client: ClientId) -> bool {
        let Ok(raw) = std::str::from_utf8(raw) else {
            return false;
        };
        let (metadata, _) = split_osc99_payload(raw);
        let metadata = parse_osc99_metadata(metadata);
        let Some(id) = metadata
            .get("i")
            .and_then(|id| id.strip_prefix("yinz-notification-"))
            .and_then(|id| id.parse::<u64>().ok())
            .map(NotificationId::new)
        else {
            return false;
        };
        // Query/alive/close responses are not clicks.
        if metadata
            .get("p")
            .is_none_or(|p| !Osc99PayloadType::from_metadata_value(p).is_control_request())
            && let Some(record) = self
                .notices
                .notification_history
                .iter()
                .find(|record| record.info.id == id)
        {
            self.activate_notification(
                id,
                record.pane_id,
                record.on_click.clone(),
                client,
                Instant::now(),
            );
        }
        true
    }

    pub(super) fn consume_pane_desktop_notification(
        &mut self,
        pane_id: PaneId,
        raw: &[u8],
        now: Instant,
    ) {
        let Ok(raw) = std::str::from_utf8(raw) else {
            return;
        };
        let (metadata, _) = split_osc99_payload(raw);
        let metadata = parse_osc99_metadata(metadata);
        let Some(forwarded_id) = metadata.get("i") else {
            return;
        };
        let target = self
            .notices
            .notification_history
            .iter()
            .rev()
            .find(|record| {
                record.pane_id == Some(pane_id)
                    && record.forwarded_id.as_deref() == Some(*forwarded_id)
                    && record.info.outcome.as_ref().is_some_and(|outcome| {
                        !outcome.suppressed
                            && matches!(
                                outcome.delivery,
                                NotificationDelivery::Desktop | NotificationDelivery::Both
                            )
                    })
            })
            .map(|record| record.info.id);
        if let Some(id) = target {
            self.consume_notification(id, now);
            self.dismiss_notification(id, now).non_fatal();
        }
    }

    fn commit_notifications(&mut self) -> Result<()> {
        let mut changed = false;
        while let Some(mut pending) = self.notices.notification_policy.pop_ready() {
            let decision = pending
                .decision
                .take()
                .unwrap_or(NotificationDecision::Pass);
            let replaced = matches!(decision, NotificationDecision::Replace { .. });
            let outcome =
                NotificationResolution::from_decision(pending.original, decision, pending.fallback);
            let id = outcome.original.id;
            let pane = outcome.original.pane_id;
            let desktop = if replaced && outcome.original.source == NotificationSource::Osc99 {
                rewrite_desktop(&pending.desktop, &outcome)
            } else {
                pending.desktop
            };
            let forwarded_id = match (pane, pending.osc99_identity) {
                (Some(PaneId::Terminal(terminal)), Some((id, wants_report))) => {
                    let metadata =
                        namespace_notification_id(&format!("i={id}"), terminal, wants_report);
                    parse_osc99_metadata(&metadata)
                        .get("i")
                        .map(|id| (*id).to_owned())
                },
                _ => None,
            };
            let text = outcome.message();
            let now = Instant::now();
            // No client to show it to. Before the first one ever connects the notification waits
            // for it; once the session has had a client, a detached session only records it.
            let attended = !self.core.connected_clients.borrow().is_empty();
            let show_toast =
                !outcome.suppressed && attended && self.shows_as_toast(outcome.delivery);
            if !outcome.suppressed
                && !attended
                && let Some(held) = self.notices.toasts_before_first_client.as_mut()
            {
                let timeout = Duration::from_secs(self.notices.notification_timeout_secs.get());
                held.push(Held {
                    id,
                    until: (outcome.delivery == NotificationDelivery::Desktop)
                        .then(|| now.checked_add(timeout))
                        .flatten(),
                });
            }
            self.with_notification_stack_change(now, |screen| {
                screen
                    .notices
                    .notification_history
                    .push(NotificationRecord {
                        info: NotificationInfo {
                            id,
                            received_at_unix_ms: outcome.original.received_at_unix_ms,
                            message: text.clone(),
                            outcome: Some(outcome.clone()),
                        },
                        pane_id: pane,
                        on_click: pending.on_click.clone(),
                        pending: !outcome.suppressed,
                        forwarded_id,
                    });
                if show_toast {
                    screen
                        .notices
                        .notifications
                        .insert(0, Notification::new(id, text, pane, pending.on_click, now));
                }
            });
            self.notices.notification_browsers_saw_arrival();
            self.sync_animation_clock(now)?;
            if !outcome.suppressed {
                if show_toast {
                    self.core
                        .bus
                        .senders
                        .send_to_background_jobs(BackgroundJob::DismissNotification(
                            id,
                            self.notices.notification_timeout_secs,
                        ))
                        .context("schedule notification dismissal")?;
                }
                if matches!(
                    outcome.delivery,
                    NotificationDelivery::Desktop | NotificationDelivery::Both
                ) {
                    if let Some(PaneId::Terminal(terminal)) = pane.filter(|_| {
                        outcome.original.source != NotificationSource::Toast
                            && (!replaced || outcome.original.source == NotificationSource::Osc99)
                    }) {
                        self.deliver_desktop_notifications(desktop, terminal);
                    } else {
                        self.deliver_policy_desktop(&outcome);
                    }
                }
            }
            self.core
                .bus
                .senders
                .send_to_plugin(PluginInstruction::Update(vec![(
                    None,
                    None,
                    Event::NotificationResolved(outcome),
                )]))
                .context("publish resolved notification")?;
            changed = true;
        }
        if changed {
            self.render()?;
        }
        Ok(())
    }
}

impl Screen {
    /// Whether the session draws a notification of this `delivery` itself, for the clients it
    /// has now. A native window has no system notification to give a desktop request to, so the
    /// session draws that one too, and then every client sees it. It does not for a window that
    /// shows another session, nor where the user wants no desktop notifications.
    fn shows_as_toast(&self, delivery: NotificationDelivery) -> bool {
        match delivery {
            NotificationDelivery::Toast | NotificationDelivery::Both => true,
            NotificationDelivery::Desktop => {
                self.core.connected_clients.borrow().iter().any(|client| {
                    self.core.native_render_clients.contains_key(client)
                        && !self.core.parked_clients.contains(client)
                        && self.notification_protocol_for_client(client)
                            != NotificationProtocol::Off
                })
            },
        }
    }

    /// A client has just been registered. If it is the session's first, it is shown the toasts
    /// committed before it, unless something consumed them or they expired meanwhile, each with
    /// its full timeout since nobody has seen it yet. Later clients find nothing held.
    pub(super) fn show_toasts_held_for_the_first_client(
        &mut self,
        client_id: ClientId,
    ) -> Result<()> {
        let Some(held) = self.notices.toasts_before_first_client.take() else {
            return Ok(());
        };
        let (toasts, desktop) = held.into_iter().partition(|held| {
            self.held_notification(held)
                .and_then(|record| record.info.outcome.as_ref())
                .is_some_and(|outcome| self.shows_as_toast(outcome.delivery))
        });
        // A window that attaches to a running session says what it is only after this.
        self.notices.desktop_held_for_a_window = Some((client_id, desktop));
        self.show_held_toasts(toasts)
    }

    /// The client has turned out to be a native window. If it is the session's first client, it
    /// is shown the desktop notifications from before it, which only a window gets as toasts.
    pub(super) fn show_desktop_held_for_a_window(&mut self, client_id: ClientId) -> Result<()> {
        match self
            .notices
            .desktop_held_for_a_window
            .take_if(|(first, _)| *first == client_id)
        {
            Some((_, held)) if self.shows_as_toast(NotificationDelivery::Desktop) => {
                self.show_held_toasts(held)
            },
            _ => Ok(()),
        }
    }

    fn held_notification(&self, held: &Held) -> Option<&NotificationRecord> {
        if held.until.is_some_and(|until| self.frame_now() >= until) {
            return None;
        }
        self.notices
            .notification_history
            .iter()
            .find(|record| record.info.id == held.id && record.pending)
    }

    fn show_held_toasts(&mut self, held: Vec<Held>) -> Result<()> {
        let toasts: Vec<Notification> = held
            .iter()
            .filter_map(|held| self.held_notification(held))
            .map(|record| {
                Notification::new(
                    record.info.id,
                    record.info.message.clone(),
                    record.pane_id,
                    record.on_click.clone(),
                    Instant::now(),
                )
            })
            .collect();
        if toasts.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        let ids: Vec<NotificationId> = toasts.iter().map(|toast| toast.id).collect();
        self.with_notification_stack_change(now, |screen| {
            // Newest first, as `commit_notifications` stacks them.
            for toast in toasts {
                screen.notices.notifications.insert(0, toast);
            }
        });
        self.sync_animation_clock(now)?;
        for id in ids {
            self.core
                .bus
                .senders
                .send_to_background_jobs(BackgroundJob::DismissNotification(
                    id,
                    self.notices.notification_timeout_secs,
                ))
                .context("schedule notification dismissal")?;
        }
        Ok(())
    }
}

fn rewrite_desktop(
    raw: &[PendingNotification],
    outcome: &NotificationResolution,
) -> Vec<PendingNotification> {
    let title = yinz_types::text::clean_string_from_control_and_linebreak(&outcome.title);
    let body = yinz_types::text::clean_string_from_control_and_linebreak(&outcome.body);
    let mut metadata = BTreeMap::new();
    let mut retained = vec![];
    let mut terminator = "\u{7}".to_owned();
    let mut wants_report = false;
    for chunk in raw {
        if let PendingNotification::Osc99 {
            payload,
            terminator: end,
            wants_report: report,
            ..
        } = chunk
        {
            let (params, content) = split_osc99_payload(payload);
            let fields = parse_osc99_metadata(params);
            if fields.get("p").is_some_and(|p| {
                Osc99PayloadType::from_metadata_value(p) == Osc99PayloadType::Other
            }) {
                // Preserve non-text payloads, but complete only after the rewritten body.
                let params = params
                    .split(':')
                    .filter(|field| !field.starts_with("d="))
                    .collect::<Vec<_>>()
                    .join(":");
                retained.push(PendingNotification::Osc99 {
                    payload: format!("{params}:d=0;{content}"),
                    terminator: end.clone(),
                    wants_report: *report,
                    display: None,
                });
            }
            for (k, v) in fields {
                metadata.insert(k.to_owned(), v.to_owned());
            }
            terminator = end.clone();
            wants_report = *report;
        }
    }
    for key in ["p", "e", "d"] {
        metadata.remove(key);
    }
    let params = metadata
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(":");
    retained.extend([
        PendingNotification::Osc99 {
            payload: format!("{params}:p=title:d=0:e=0;{title}"),
            terminator: terminator.clone(),
            wants_report,
            display: None,
        },
        PendingNotification::Osc99 {
            payload: format!("{params}:p=body:d=1:e=0;{body}"),
            terminator,
            wants_report,
            display: Some((title, body)),
        },
    ]);
    retained
}

impl crate::screen::NotificationController {
    pub(in crate::screen) fn bind_notification_request(
        &mut self,
        id: NotificationId,
        plugin: PluginId,
        instance: PluginInstanceId,
    ) {
        if let Some(pending) = self
            .notification_policy
            .pending
            .iter_mut()
            .find(|p| p.original.id == id)
            && pending.policy == Some(plugin)
            && pending.instance.is_none()
            && pending.decision.is_none()
            && Instant::now() < pending.deadline
        {
            pending.instance = Some(instance);
            pending.deadline = Instant::now() + POLICY_TIMEOUT;
        }
    }
    pub(in crate::screen) fn forget_notification_assemblies(&mut self, pane: PaneId) {
        if let PaneId::Terminal(pane) = pane {
            self.notification_policy
                .assemblies
                .retain(|(owner, _), _| *owner != pane);
        }
    }
    pub(in crate::screen) fn notification_deadline(&self) -> Option<Duration> {
        self.notification_policy
            .pending
            .iter()
            .filter(|p| p.decision.is_none())
            .map(|p| p.deadline.saturating_duration_since(Instant::now()))
            .min()
    }
    pub(in crate::screen) fn notification_data(
        &mut self,
        source: NotificationSource,
        pane_id: Option<PaneId>,
        plugin_id: Option<PluginId>,
        title: String,
        body: String,
    ) -> NotificationData {
        let id = self.next_notification_id;
        self.next_notification_id = NotificationId::new(id.get() + 1);
        NotificationData {
            id,
            received_at_unix_ms: UnixMillis::try_from(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis(),
            )
            .unwrap_or_else(|_| UnixMillis::new(u64::MAX)),
            source,
            pane_id,
            plugin_id,
            title,
            body,
            delivery: if source == NotificationSource::Toast {
                NotificationDelivery::Toast
            } else {
                NotificationDelivery::Desktop
            },
        }
    }
}

impl NotificationPolicy {
    fn pop_ready(&mut self) -> Option<Pending> {
        self.pending.pop_front_if(|p| p.decision.is_some())
    }

    fn resolve(
        &mut self,
        id: NotificationId,
        decision: NotificationDecision,
        plugin: PluginId,
        instance: PluginInstanceId,
    ) -> bool {
        let Some(pending) = self.pending.iter_mut().find(|p| p.original.id == id) else {
            return false;
        };
        if pending.policy != Some(plugin)
            || pending.instance != Some(instance)
            || pending.decision.is_some()
            || Instant::now() >= pending.deadline
        {
            return false;
        }
        if let NotificationDecision::Replace { title, body, .. } = &decision
            && title.as_ref().unwrap_or(&pending.original.title).len()
                + body.as_ref().unwrap_or(&pending.original.body).len()
                > MAX_NOTIFICATION_REPLACEMENT_BYTES
        {
            pending.fallback("replacement_too_large");
            return true;
        }
        pending.decision = Some(decision);
        true
    }

    fn expire(&mut self, now: Instant) {
        for pending in &mut self.pending {
            if pending.decision.is_none() && now >= pending.deadline {
                pending.fallback("policy_timeout");
            }
        }
    }

    fn reconfigure(&mut self, plugin: Option<PluginId>, reason: Option<String>) {
        for pending in &mut self.pending {
            pending.fallback("policy_reconfigured");
        }
        self.plugin = plugin;
        self.available = plugin.is_some();
        self.unavailable_reason = reason;
    }
    fn unavailable(&mut self, plugin: PluginId, reason: &str, disable: bool) -> bool {
        if self.plugin != Some(plugin) {
            return false;
        }
        for pending in &mut self.pending {
            pending.fallback(reason);
        }
        self.available = !disable;
        self.unavailable_reason = disable.then(|| reason.to_owned());
        true
    }
    fn release_assemblies(&mut self, reason: &str) -> Vec<(TerminalId, Vec<PendingNotification>)> {
        let mut raw = vec![];
        for ((pane, _), assembly) in &mut self.assemblies {
            if !assembly.chunks.is_empty() {
                raw.push((*pane, std::mem::take(&mut assembly.chunks)));
                assembly.bytes = 0;
                assembly.bypass = Some(reason.into());
            }
        }
        raw
    }
    fn prepare(
        &self,
        original: NotificationData,
        desktop: Vec<PendingNotification>,
        osc99_identity: Option<(String, bool)>,
        on_click: Option<NotificationClick>,
        completion: Option<NotificationEnd>,
        fallback: Option<String>,
    ) -> Pending {
        let policy = self
            .plugin
            .filter(|id| self.available && original.plugin_id != Some(*id));
        let fallback = fallback.or_else(|| self.unavailable_reason.clone());
        Pending {
            original,
            desktop,
            osc99_identity,
            on_click,
            _completion: completion,
            policy,
            instance: None,
            deadline: Instant::now() + POLICY_DELIVERY_TIMEOUT,
            decision: None,
            fallback,
        }
    }
    fn flush_overflow(&mut self, pending: &mut Pending) -> bool {
        let bytes = self.pending.iter().map(Pending::bytes).sum::<usize>()
            + self.assemblies.values().map(|a| a.bytes).sum::<usize>();
        if self.pending.len() >= MAX_PENDING_NOTIFICATIONS
            || bytes.saturating_add(pending.bytes()) > MAX_BYTES
        {
            for queued in &mut self.pending {
                queued.fallback("pending_overflow");
            }
            pending.fallback("pending_overflow");
            return true;
        }
        false
    }
    fn enqueue(
        &mut self,
        mut pending: Pending,
        senders: &yinz_bus::thread_bus::ThreadSenders,
    ) -> Result<()> {
        if pending.decision.is_some() {
            // Already decided, as for a suppressed Claude idle reminder.
        } else if pending.policy.is_none() || pending.fallback.is_some() {
            pending.decision = Some(NotificationDecision::Pass);
        } else if let Some(plugin) = pending.policy {
            senders
                .send_to_plugin(PluginInstruction::Update(vec![(
                    Some(plugin),
                    None,
                    Event::NotificationRequested(pending.original.clone()),
                )]))
                .context("request notification policy")?;
        }
        self.pending.push_back(pending);
        Ok(())
    }
}
