use super::wait::STEERED_MESSAGE;
use super::*;
use yinz_types::agent::control::{valid_web_identity, WebAgentAction, WebTerminalInput};

use yinz_types::web::decode_terminal_bytes;

pub(in crate::controller) enum Completion {
    Close(close_completed::AgentClose),
    Refresh,
    Recover {
        pane: PaneId,
        agent: AgentInfo,
        revision: u64,
        client: Reply,
    },
    Visibility {
        pane: PaneId,
        client: Reply,
    },
    Restarted {
        client: Reply,
        response: Box<AgentResponse>,
    },
}
/// Parked `TerminalWait` reads, across all panes. Beyond this, a wait is answered at once.
pub(in crate::controller) const MAX_TERMINAL_WAITS: usize = 32;

/// How long a browser counts as watching a pane after a read. Longer than the gap between two
/// reads, also when the browser polls or reconnects.
pub const WEB_TERMINAL_VIEW_TIME: Duration = Duration::from_secs(10);

/// A `TerminalWait` read held until its pane has output past `after`, its deadline
/// passes, the pane pauses in desktop scrollback, or the pane goes away. Release
/// replays it as a guarded `Terminal` read, so
/// identity, scrollback and snapshot handling match an immediate read.
pub(in crate::controller) struct TerminalWait {
    client: Reply,
    pane: PaneId,
    expected_kind: String,
    expected_session_id: String,
    after: Option<String>,
    deadline: Instant,
}

impl super::AgentController {
    pub(in crate::controller) fn release_web_terminal_waits(
        &mut self,
        host: &mut impl AgentHost,
        now: Instant,
    ) {
        if self.web_terminal_waits.is_empty() {
            return;
        }
        let ready: Vec<_> = self
            .web_terminal_waits
            .extract_if(.., |wait| {
                // A pane paused in desktop scrollback holds its output back, so tell the
                // reader now instead of at the deadline. The replayed read reports it.
                now >= wait.deadline
                    || host.web_terminal_has_update(wait.pane, wait.after.as_deref())
                    || host.terminal_output_paused(wait.pane)
            })
            .collect();
        for wait in ready {
            let request = AgentRequest::WebGuarded {
                pane_id: wait.pane,
                expected_kind: wait.expected_kind,
                expected_session_id: wait.expected_session_id,
                action: WebAgentAction::Terminal { after: wait.after },
            };
            // A guarded terminal read always completes within this turn.
            let _ = self.handle(host, request, wait.client, now);
        }
    }

    /// The panes that someone watches in the web app: with a parked read, or one not long ago.
    pub fn web_terminal_viewed_panes(&self) -> impl Iterator<Item = PaneId> + '_ {
        self.web_terminal_waits
            .iter()
            .map(|wait| wait.pane)
            .chain(self.web_terminal_views.keys().copied())
    }

    /// When the next pane may stop being watched, unless it is read again.
    pub fn web_terminal_view_expiry(&self) -> Option<Instant> {
        self.web_terminal_views.values().copied().min()
    }

    pub fn expire_web_terminal_views(&mut self, now: Instant) {
        self.web_terminal_views.retain(|_, until| *until > now);
    }

    pub(in crate::controller) fn web_terminal_wait_deadline(
        &self,
        now: Instant,
    ) -> Option<Duration> {
        self.web_terminal_waits
            .iter()
            .map(|wait| wait.deadline.saturating_duration_since(now))
            .min()
    }

    pub(in crate::controller) fn detach_web_terminal_waits(&mut self, client: ClientId) {
        self.web_terminal_waits
            .retain(|wait| !matches!(wait.client, Reply::Client(id) if id == client));
    }

    pub(super) fn expire_web_snapshots(&mut self, host: &mut impl AgentHost, now: Instant) {
        for (pane, _) in self
            .web_snapshot_deadlines
            .extract_if(|_, deadline| *deadline <= now)
        {
            host.clear_web_terminal_snapshot(pane);
        }
    }

    fn web_terminal_input(
        &mut self,
        host: &mut impl AgentHost,
        pane: PaneId,
        status: &AgentStatus,
        data: WebTerminalInput,
    ) -> AgentResponse {
        let verified = match self.verify_agent_input(host, pane, status) {
            Ok(state) => state,
            Err((outcome, message)) => {
                return self.agent_result(host, pane, outcome, Some(message.into()));
            },
        };
        let result = match data {
            WebTerminalInput::Key(key) => {
                self.write_verified_input(host, pane, status, verified, |host| {
                    host.write_key(pane, key, None)
                })
            },
            WebTerminalInput::Bytes(encoded) => {
                let Some(bytes) = decode_terminal_bytes(&encoded, false) else {
                    return AgentResponse::new(AgentOutcome::Rejected);
                };
                self.write_verified_input(host, pane, status, verified, |host| {
                    host.write_web_terminal_bytes(pane, bytes, true)
                })
            },
            WebTerminalInput::Mouse { mouse } => {
                let Some(bytes) = decode_terminal_bytes(&mouse, true) else {
                    return AgentResponse::new(AgentOutcome::Rejected);
                };
                host.write_web_terminal_bytes(pane, bytes, false)
            },
        };
        match result {
            Ok(()) => AgentResponse::new(AgentOutcome::Ok),
            Err(error) => {
                let mut response = AgentResponse::new(AgentOutcome::Failed);
                response.message = Some(error.to_string());
                response
            },
        }
    }

    pub(in crate::controller) fn handle(
        &mut self,
        host: &mut impl AgentHost,
        request: AgentRequest,
        client: Reply,
        now: Instant,
    ) -> Option<Completion> {
        use AgentRequest::*;
        let prompt = matches!(
            request,
            Prompt { .. }
                | WebGuarded {
                    action: WebAgentAction::Prompt { .. },
                    ..
                }
                | WebPeerGuarded {
                    action: WebAgentAction::Prompt { .. },
                    ..
                }
        );
        let handle = || self.handle_request(host, request, client, now);
        if prompt {
            yinz_types::agent::provider::with_current_snapshot(handle)
        } else {
            handle()
        }
    }

    fn handle_request(
        &mut self,
        host: &mut impl AgentHost,
        request: AgentRequest,
        client: Reply,
        now: Instant,
    ) -> Option<Completion> {
        use AgentRequest::*;
        // Check the complete identity in this instruction turn, before lowering to the
        // existing control state machine (which keeps its asynchronous identity fences).
        let mut web_command = false;
        let (request, instance_matches) = match request {
            CaptureController { pane_ref, pane_id } => {
                let response = match self.capture_controller(host, &pane_ref, pane_id) {
                    Ok(response) => response,
                    Err(outcome) => AgentResponse::new(outcome),
                };
                self.agent_reply(host, &client, response);
                return None;
            },
            WebPeerGuarded {
                expected_instance,
                pane_id,
                expected_kind,
                expected_session_id,
                action: action @ (WebAgentAction::VerifyIdentity | WebAgentAction::VerifyFocus),
            } => {
                let outcome = self.verify_web_peer(
                    host,
                    &expected_instance,
                    pane_id,
                    &expected_kind,
                    &expected_session_id,
                    action == WebAgentAction::VerifyFocus,
                );
                self.agent_reply(host, &client, AgentResponse::new(outcome));
                return None;
            },
            WebPeerGuarded {
                expected_instance,
                pane_id,
                expected_kind,
                expected_session_id,
                action,
            } => (
                WebGuarded {
                    pane_id,
                    expected_kind,
                    expected_session_id,
                    action,
                },
                expected_instance == host.instance_id().to_string(),
            ),
            request => (request, true),
        };
        let request = match request {
            WebGuarded {
                pane_id,
                expected_kind,
                expected_session_id,
                action,
            } => {
                let submission_id = action.submission_id().map(str::to_owned);
                let valid =
                    valid_web_identity(&expected_kind) && valid_web_identity(&expected_session_id);
                let status = if instance_matches && valid {
                    self.agent_status(host, pane_id, None).filter(|status| {
                        status.agent.kind == expected_kind
                            && status.agent.session_id.as_deref()
                                == Some(expected_session_id.as_str())
                    })
                } else {
                    None
                };
                let Some(status) = status else {
                    let mut response = AgentResponse::new(AgentOutcome::TargetChanged);
                    response.message = Some("Agent disappeared or changed identity".into());
                    response.submission_id = submission_id;
                    self.agent_reply(host, &client, response);
                    return None;
                };
                if let Err(message) = action.validate() {
                    let mut response = AgentResponse::new(AgentOutcome::Rejected);
                    response.message = Some(message.into());
                    response.submission_id = submission_id;
                    self.agent_reply(host, &client, response);
                    return None;
                }
                if matches!(
                    action,
                    WebAgentAction::Terminal { .. } | WebAgentAction::TerminalWait { .. }
                ) {
                    self.web_terminal_views
                        .insert(pane_id, now + WEB_TERMINAL_VIEW_TIME);
                }
                web_command = matches!(&action, WebAgentAction::Prompt { text, .. } if Provider::for_kind(&expected_kind).web_command(text));
                if matches!(
                    action,
                    WebAgentAction::Terminal { .. }
                        | WebAgentAction::TerminalWait { .. }
                        | WebAgentAction::TerminalInput { .. }
                        | WebAgentAction::SendKeys { .. }
                ) && host.terminal_output_paused(pane_id)
                {
                    let mut response = AgentResponse::new(AgentOutcome::Rejected);
                    response.message =
                        Some("Terminal paused while the desktop pane is in scrollback".into());
                    self.agent_reply(host, &client, response);
                    return None;
                }
                let lowered = match action {
                    WebAgentAction::QuestionOwner { run } => {
                        let mut response = AgentResponse::new(AgentOutcome::TargetChanged);
                        if status.agent.history_run().as_ref() == Some(&run)
                            && host
                                .pane_info(pane_id)
                                .is_some_and(|pane| !pane.process.exited && !pane.process.is_held)
                        {
                            response.outcome = AgentOutcome::Ok;
                            response.output = host.question_supervisor(pane_id);
                        }
                        self.agent_reply(host, &client, response);
                        return None;
                    },
                    WebAgentAction::SubmissionStatus { submission_id } => {
                        let mut response = AgentResponse::new(AgentOutcome::StatusUnavailable);
                        if let Some(receipt) = self.submission(pane_id, &submission_id)
                            && receipt.kind == expected_kind
                            && receipt.conversation.as_deref() == Some(&expected_session_id)
                        {
                            response.acknowledged = receipt.acknowledged;
                            response.turn_id.clone_from(&receipt.turn_id);
                            response.prompt_delivery = receipt.prompt_delivery;
                            if let Some(result) = &receipt.result {
                                response.outcome = result.outcome;
                                response.message.clone_from(&result.message);
                            } else if receipt.acknowledged {
                                response.outcome = AgentOutcome::Submitted;
                            } else if receipt.steered {
                                response.outcome = AgentOutcome::Steered;
                                response.message = Some(STEERED_MESSAGE.into());
                            } else if let Some(blocker) =
                                self.parked_blocker(pane_id, &submission_id)
                            {
                                response.message = Some(format!(
                                    "queued behind submission {blocker}; not sent yet"
                                ));
                            }
                        }
                        response.submission_id = Some(submission_id);
                        self.agent_reply(host, &client, response);
                        return None;
                    },
                    WebAgentAction::DiscardUnconfirmed { submission_id } => {
                        let response = self.discard_unconfirmed(pane_id, &status, &submission_id);
                        self.agent_reply(host, &client, response);
                        return None;
                    },
                    WebAgentAction::Terminal { after } => {
                        self.expire_web_snapshots(host, now);
                        let mut response = AgentResponse::new(AgentOutcome::Ok);
                        response.terminal = host.web_terminal_frame(pane_id, after.as_deref());
                        if response
                            .terminal
                            .as_ref()
                            .is_some_and(|frame| frame.snapshot_continues)
                        {
                            self.web_snapshot_deadlines
                                .insert(pane_id, now + Duration::from_secs(60));
                        }
                        self.agent_reply(host, &client, response);
                        return None;
                    },
                    WebAgentAction::TerminalWait { after, wait_ms } => {
                        if self.web_terminal_waits.len() < MAX_TERMINAL_WAITS
                            && !host.web_terminal_has_update(pane_id, after.as_deref())
                        {
                            self.web_terminal_waits.push(TerminalWait {
                                client,
                                pane: pane_id,
                                expected_kind,
                                expected_session_id,
                                after,
                                deadline: now + Duration::from_millis(wait_ms.into()),
                            });
                            return None;
                        }
                        let request = WebGuarded {
                            pane_id,
                            expected_kind,
                            expected_session_id,
                            action: WebAgentAction::Terminal { after },
                        };
                        return self.handle(host, request, client, now);
                    },
                    WebAgentAction::TerminalInput { data } => {
                        let response = self.web_terminal_input(host, pane_id, &status, data);
                        self.agent_reply(host, &client, response);
                        return None;
                    },
                    action => action.lower(pane_id, expected_session_id),
                };
                match lowered {
                    Ok(request) => request,
                    Err(message) => {
                        let mut response = AgentResponse::new(AgentOutcome::Rejected);
                        response.message = Some(message);
                        response.submission_id = submission_id;
                        self.agent_reply(host, &client, response);
                        return None;
                    },
                }
            },
            request => request,
        };
        if matches!(
            &request,
            CloseoutSupport | CloseoutSnapshot { .. } | CloseoutClose { .. }
        ) {
            return self
                .controller_closeout(host, request, &client)
                .map(Completion::Close);
        }
        let (pane, expected) = match &request {
            CaptureController { .. }
            | NotifyIfYielded { .. }
            | WebGuarded { .. }
            | WebPeerGuarded { .. } => {
                unreachable!("handled above")
            },
            Restart {
                pane_id,
                prompt,
                session,
            } => {
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                match self.restart_agent_pane(host, *pane_id, prompt.as_deref(), *session, None) {
                    Ok(restarted) => {
                        response.restarted = Some(restarted);
                        return Some(Completion::Restarted {
                            client,
                            response: Box::new(response),
                        });
                    },
                    Err(message) => {
                        response.outcome = AgentOutcome::Rejected;
                        response.message = Some(message);
                    },
                }
                self.agent_reply(host, &client, response);
                return None;
            },
            LaunchSupport => {
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                response.output = Some(yinz_types::agent::launch::CAPABILITY.to_owned());
                response.server_instance =
                    Some(yinz_bus::agent_launch::server_instance().to_owned());
                response.launch_features = yinz_types::agent::launch::LAUNCH_FEATURES
                    .iter()
                    .map(|feature| (*feature).to_owned())
                    .collect();
                response.prompt_kinds = Some(yinz_types::agent::control::prompt_kinds());
                self.agent_reply(host, &client, response);
                return None;
            },
            CloseoutSupport
            | CloseoutSnapshot { .. }
            | CloseoutClose { .. }
            | Launch { .. }
            | LaunchStatus { .. } => {
                let mut response = AgentResponse::new(AgentOutcome::Rejected);
                response.message = Some("launch transactions require the host coordinator".into());
                self.agent_reply(host, &client, response);
                return None;
            },
            SpawnStackSupport => {
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                response.output = Some("agent-controller-stack-v1".into());
                self.agent_reply(host, &client, response);
                return None;
            },
            SpawnPlacementSupport => {
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                response.output = Some("agent-tab-placement-v1".into());
                self.agent_reply(host, &client, response);
                return None;
            },
            SpawnSuppressedSupport => {
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                response.output = Some("agent-suppressed-v1".into());
                self.agent_reply(host, &client, response);
                return None;
            },
            SpawnBubblewrapSupport => {
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                response.output = Some("agent-bubblewrap-v1".into());
                self.agent_reply(host, &client, response);
                return None;
            },
            List { .. } => {
                let mut response = AgentResponse::new(AgentOutcome::Ok);
                response.agents = host
                    .pane_ids()
                    .into_iter()
                    .filter_map(|id| {
                        self.agent_status(host, id, None)
                            .or_else(|| self.detected_agent_status(host, id))
                    })
                    .filter(|status| status.agent.state != AgentState::Exited)
                    .collect();
                self.agent_reply(host, &client, response);
                return None;
            },
            Spawn { .. } | SpawnNewProject { .. } | CreateProject { .. } | Usage { .. } => {
                self.agent_reply(host, &client, AgentResponse::new(AgentOutcome::Rejected));
                return None;
            },
            ClearDraft {
                pane_id,
                expected_session_id,
                ..
            }
            | Recover {
                pane_id,
                expected_session_id,
                ..
            } => (
                *pane_id,
                (!expected_session_id.is_empty()).then_some(expected_session_id.as_str()),
            ),
            CloseCompleted {
                pane_id,
                expected_session_id,
                ..
            }
            | Status {
                pane_id,
                expected_session_id,
            }
            | Show {
                pane_id,
                expected_session_id,
            }
            | Hide {
                pane_id,
                expected_session_id,
            }
            | Read {
                pane_id,
                expected_session_id,
                ..
            }
            | SendKeys {
                pane_id,
                expected_session_id,
                ..
            }
            | Prompt {
                pane_id,
                expected_session_id,
                ..
            }
            | Wait {
                pane_id,
                expected_session_id,
                ..
            }
            | WaitTurn {
                pane_id,
                expected_session_id,
                ..
            } => (*pane_id, expected_session_id.as_deref()),
        };
        let requested_submission = match &request {
            WaitTurn { submission_id, .. } => Some(submission_id.clone()),
            _ => None,
        };
        let reject = |screen: &Self, outcome, message: &str| {
            screen.reject_control(
                host,
                &client,
                pane,
                requested_submission.as_deref(),
                outcome,
                message,
            )
        };
        if !matches!(pane, PaneId::Terminal(_)) {
            reject(
                self,
                AgentOutcome::Rejected,
                "target must be a terminal pane",
            );
            return None;
        }
        if let WaitTurn {
            submission_id,
            timeout_ms,
            ..
        } = &request
        {
            if let Err(message) = validate_submission_id(submission_id) {
                reject(self, AgentOutcome::Rejected, message);
                return None;
            }
            if deadline(now, *timeout_ms).is_none() {
                reject(
                    self,
                    AgentOutcome::Rejected,
                    "timeout must be between 1ms and 24h",
                );
                return None;
            }
            self.prune_closed_agents(now);
            if self
                .agent_status(host, pane, None)
                .is_none_or(|status| status.agent.state == AgentState::Exited)
                && let Some((_, proof, _, _)) =
                    self.closed_agent_submissions
                        .iter()
                        .rev()
                        .find(|(_, proof, revision, _)| {
                            (host.pane_info(pane).is_none()
                                || *revision == host.agent_input_revision(pane))
                                && proof.pane_id == pane
                                && proof.submission_id == *submission_id
                                && expected == Some(proof.conversation_id.as_str())
                        })
            {
                let mut response = AgentResponse::new(AgentOutcome::Completed);
                response.submission_id = Some(proof.submission_id.clone());
                response.turn_id = proof.turn_id.clone();
                response.acknowledged = true;
                response.prompt_delivery = Some(proof.prompt_delivery);
                response.message = proof.message.clone();
                response.retained_submission = Some(proof.clone());
                self.agent_reply(host, &client, response);
                return None;
            }
        }
        let status = self.agent_status(host, pane, None);
        // SessionEnd clears the live record before a managed command enters its held state.
        let held_conversation = matches!(request, Show { .. } | Hide { .. })
            .then(|| host.held_agent_conversation(pane))
            .flatten();
        let Some(conversation) = status
            .as_ref()
            .map(|s| s.agent.session_id.as_deref())
            .or(held_conversation)
        else {
            // Between a submitted `/clear` or `/new` ending the old conversation and the new
            // one starting there is no record. An unpinned wait then waits for the new one.
            if let (
                None,
                Wait {
                    until, timeout_ms, ..
                },
            ) = (expected, &request)
            {
                let clearing = self
                    .agent_clear_inputs
                    .get(&pane)
                    .filter(|input| input.session_ended && now < input.deadline)
                    .map(|input| input.kind.clone());
                if let (Some(kind), Some(deadline)) = (clearing, deadline(now, *timeout_ms)) {
                    self.agent_controls.push(Pending {
                        client: Some(client.clone()),
                        pane,
                        kind,
                        conversation: None,
                        deadline: Some(deadline),
                        input_revision: host.agent_input_revision(pane),
                        prompt: None,
                        command: false,
                        submission_id: None,
                        clear: false,
                        steering: false,
                        wait: true,
                        until: *until,
                        session_ended: true,
                        abandoned: false,
                        blocks_steering: false,
                        resolved: false,
                        stage: DeliveryStage::None,
                        submit_key: KeyWithModifier::new(BareKey::Enter),
                        submit_delay: Duration::ZERO,
                        last_write_at: None,
                        superseded: false,
                        abandon: None,
                        accept_steered: false,
                        queued: false,
                        waiting_report: None,
                        command_resets: false,
                        declared_reset: false,
                        after_reset: false,
                        mid_turn: MidTurn::Refused,
                        beside_turn: None,
                        submitted_revision: None,
                    });
                    return None;
                }
            }
            let info = host.pane_info(pane);
            let exited =
                info.as_ref().is_some_and(|info| info.process.exited) && host.pane_is_agent(pane);
            let (outcome, message) = if info.is_none() {
                (AgentOutcome::TargetNotFound, "target pane does not exist")
            } else if exited {
                (AgentOutcome::TargetExited, "agent process has exited")
            } else if self.detected_agent_status(host, pane).is_some() {
                (
                    AgentOutcome::NotAgent,
                    "target runs an agent that Yinz did not launch; relaunch it with agent spawn to control it",
                )
            } else {
                (AgentOutcome::NotAgent, "target does not contain an agent")
            };
            // A conversation pin supplies a prior identity; an unpinned lookup does not.
            let outcome = if expected.is_some() {
                if info.is_none() {
                    AgentOutcome::TargetClosed
                } else {
                    AgentOutcome::TargetChanged
                }
            } else {
                outcome
            };
            reject(self, outcome, message);
            return None;
        };
        if expected.is_some() && expected != conversation {
            reject(
                self,
                AgentOutcome::TargetChanged,
                "agent conversation changed",
            );
            return None;
        }
        if matches!(request, Show { .. } | Hide { .. }) {
            let suppress = matches!(request, Hide { .. });
            if let Err(message) = host.set_suppressed(pane, suppress) {
                self.reject_control(host, &client, pane, None, AgentOutcome::Rejected, message);
                return None;
            }
            return Some(Completion::Visibility { client, pane });
        }
        let status = status?;
        if web_command
            && let Prompt {
                submission_id: Some(submission_id),
                ..
            } = &request
            && let Some(submission) = self.submission(pane, submission_id)
            // A retry of a held command takes over its reply, as for a held prompt.
            && self.parked_blocker(pane, submission_id).is_none()
        {
            let mut response = self.agent_result(
                host,
                pane,
                AgentOutcome::TimedOut,
                Some(
                    "Command delivery is still uncertain; inspect the pane. No input was resent."
                        .into(),
                ),
            );
            response.submission_id = Some(submission_id.clone());
            response.prompt_delivery = submission.prompt_delivery;
            if let Some(result) = &submission.result {
                response.outcome = result.outcome;
                response.message = result.message.clone();
            }
            self.agent_reply(host, &client, response);
            return None;
        }
        // A prompt may wait behind another prompt's preparation; explicit clearing may not.
        let preparing_prompt = self
            .agent_draft_clears
            .get(&pane)
            .is_some_and(|operation| operation.prompt.is_some());
        if self.agent_draft_clears.contains_key(&pane)
            && (matches!(request, Recover { .. } | ClearDraft { .. })
                || (matches!(request, Prompt { .. }) && !preparing_prompt))
        {
            reject(
                self,
                AgentOutcome::Rejected,
                "the composer is being cleared",
            );
            return None;
        }
        match request {
            request @ ClearDraft { .. } => {
                self.start_draft_clear(host, pane, status, client, request, now)
            },
            Recover {
                expected_session_id,
                confirm_empty,
                interrupted,
                ..
            } => {
                return self.recover_agent(
                    host,
                    pane,
                    client,
                    status,
                    now,
                    expected_session_id,
                    confirm_empty,
                    interrupted,
                );
            },
            CloseCompleted {
                expected_session_id,
                submission_id,
                ..
            } => {
                if let Some(close) = self.close_completed(
                    host,
                    pane,
                    client,
                    status,
                    expected_session_id,
                    submission_id,
                ) {
                    return Some(Completion::Close(close));
                }
            },
            Status { .. } => {
                self.reply_status(host, pane, client, status);
            },
            Read { lines, .. } => {
                self.read_agent(host, pane, client, lines);
            },
            SendKeys { keys, .. } => {
                self.send_agent_keys(host, pane, client, status, keys);
            },
            Prompt {
                preserve_draft,
                prompt,
                wait,
                timeout_ms,
                submission_id,
                accept_steered,
                ..
            } => {
                let provider = yinz_types::agent::provider::registered_provider(&status.agent.kind);
                self.submit_prompt(
                    host,
                    pane,
                    status,
                    provider.as_ref().and_then(|p| p.input.as_ref()),
                    PromptRequest {
                        client,
                        now,
                        web_command,
                        preserve_draft,
                        prompt,
                        wait,
                        timeout_ms,
                        submission_id,
                        released: None,
                        accept_steered,
                    },
                );
            },
            WaitTurn {
                submission_id,
                timeout_ms,
                expected_session_id,
                ..
            } => {
                return self.wait_for_turn(
                    host,
                    pane,
                    client,
                    now,
                    submission_id,
                    timeout_ms,
                    expected_session_id,
                );
            },
            Wait {
                until, timeout_ms, ..
            } => {
                return self.wait_for_state(host, pane, client, status, now, until, timeout_ms);
            },
            List { .. }
            | Usage { .. }
            | Show { .. }
            | Hide { .. }
            | Restart { .. }
            | Spawn { .. }
            | SpawnNewProject { .. }
            | CreateProject { .. }
            | Launch { .. }
            | LaunchStatus { .. }
            | LaunchSupport
            | SpawnStackSupport
            | SpawnPlacementSupport
            | SpawnSuppressedSupport
            | CaptureController { .. }
            | NotifyIfYielded { .. }
            | CloseoutSupport
            | CloseoutSnapshot { .. }
            | CloseoutClose { .. }
            | SpawnBubblewrapSupport
            | WebGuarded { .. }
            | WebPeerGuarded { .. } => {},
        }
        None
    }
    fn controller_closeout(
        &self,
        host: &impl AgentHost,
        request: AgentRequest,
        client: &Reply,
    ) -> Option<close_completed::AgentClose> {
        use yinz_types::agent::control::CLOSEOUT_CAPABILITY;
        let mut response = AgentResponse::new(AgentOutcome::Ok);
        response.server_instance = Some(yinz_bus::agent_launch::server_instance().to_owned());
        let (pane, expected) = match request {
            AgentRequest::CloseoutSupport => {
                response.output = Some(CLOSEOUT_CAPABILITY.into());
                self.agent_reply(host, client, response);
                return None;
            },
            AgentRequest::CloseoutSnapshot { pane_id } => (pane_id, None),
            AgentRequest::CloseoutClose { fence } => (fence.pane_id, Some(fence)),
            _ => return None,
        };
        if host.tab_for_pane(pane).is_none() {
            response.outcome = AgentOutcome::TargetNotFound;
        } else {
            match self.closeout_fence(host, pane) {
                Err(message) => {
                    response.outcome = AgentOutcome::Rejected;
                    response.message = Some(message);
                },
                Ok(fence) => {
                    if let Some(expected) = expected {
                        if expected != fence {
                            response.outcome = AgentOutcome::TargetChanged;
                            response.message = Some(
                                "Controller identity, input or turn changed since the snapshot"
                                    .into(),
                            );
                        } else if !host.explicit_close_is_single_pane(pane) {
                            response.outcome = AgentOutcome::Rejected;
                            response.message =
                                Some("Controller closeout would affect other panes".into());
                        } else {
                            return Some(close_completed::AgentClose::controller(
                                pane,
                                client.clone(),
                            ));
                        }
                    } else {
                        response.closeout_target = Some(fence);
                    }
                },
            }
        }
        self.agent_reply(host, client, response);
        None
    }
    fn verify_web_peer(
        &self,
        host: &impl AgentHost,
        expected_instance: &str,
        pane_id: PaneId,
        kind: &str,
        conversation: &str,
        require_focus: bool,
    ) -> AgentOutcome {
        if expected_instance != host.instance_id().to_string()
            || !valid_web_identity(kind)
            || !valid_web_identity(conversation)
        {
            return AgentOutcome::TargetChanged;
        }
        let Some(pane) = host.pane_info(pane_id) else {
            return AgentOutcome::TargetNotFound;
        };
        let Some(agent) = pane.process.agent else {
            return AgentOutcome::TargetChanged;
        };
        if agent.kind != kind || agent.session_id.as_deref() != Some(conversation) {
            return AgentOutcome::TargetChanged;
        }
        if pane.process.exited || agent.state == AgentState::Exited {
            return AgentOutcome::TargetExited;
        }
        if require_focus && (!pane.focus.is_selectable || pane.focus.is_suppressed) {
            return AgentOutcome::Rejected;
        }
        AgentOutcome::Ok
    }
}
