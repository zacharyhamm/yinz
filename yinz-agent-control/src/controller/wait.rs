use super::*;

pub(super) const STEERED_MESSAGE: &str =
    "Sent to the working agent, which takes it up at its next opportunity.";

impl super::AgentController {
    pub(in crate::controller) fn advance_pending_controls(
        &mut self,
        host: &mut impl AgentHost,
        now: Instant,
    ) {
        self.agent_clear_inputs
            .retain(|_, input| now < input.deadline);
        if !self
            .agent_controls
            .iter()
            .any(|pending| !pending.abandoned || pending.delivery.is_some())
        {
            return;
        }
        let mut keep = Vec::new();
        let claimed: std::collections::HashMap<_, _> = self
            .agent_controls
            .iter()
            .filter_map(|pending| {
                pending
                    .not_ready_reason()
                    .map(|reason| (pending.pane, reason))
            })
            .collect();
        // Read before the claims are taken below.
        let taking_up: std::collections::HashSet<PaneId> = self
            .agent_controls
            .iter()
            .map(|pending| pending.pane)
            .filter(|pane| self.may_take_up_queued(*pane, now))
            .collect();
        let behind_idle: std::collections::HashSet<PaneId> = self
            .agent_controls
            .iter()
            .map(|pending| pending.pane)
            .filter(|pane| self.turn_behind_idle(*pane, now))
            .collect();
        let mut advances = Vec::new();
        for mut pending in std::mem::take(&mut self.agent_controls) {
            for &(pane, from, to) in &advances {
                if pending.pane == pane && pending.input_revision == from && pending.past_composer()
                {
                    pending.input_revision = to;
                }
            }
            if pending.abandoned && pending.delivery.is_none() {
                keep.push(pending);
                continue;
            }
            let mut delivery_error = None;
            let mut command_delivered = false;
            let mut steered = false;
            if let Some(delivery) = &mut pending.delivery {
                match delivery.try_recv() {
                    Ok(result) => {
                        pending.delivery = None;
                        delivery_error = result.error_message;
                        command_delivered = pending.command_enter_sent && delivery_error.is_none();
                        let submitted = std::mem::take(&mut pending.submit_receipt);
                        if submitted && pending.declared_reset && delivery_error.is_none() {
                            let settle = now + reset::SETTLE;
                            pending.settle_at = Some(
                                pending
                                    .deadline
                                    .map_or(settle, |deadline| deadline.min(settle)),
                            );
                        }
                        steered = submitted
                            && !pending.declared_reset
                            && delivery_error.is_none()
                            && pending
                                .prompt
                                .as_ref()
                                .is_some_and(|prompt| !prompt.acknowledged());
                        if !submitted
                            && !pending.command_enter_sent
                            && delivery_error.is_none()
                            && !pending.abandoned
                            && (pending.command
                                || pending
                                    .prompt
                                    .as_ref()
                                    .is_some_and(|prompt| !prompt.acknowledged()))
                        {
                            pending.enter_at = Some(now + pending.submit_delay);
                        }
                    },
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {},
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        pending.delivery = None;
                        delivery_error = Some("paste writer disconnected".into());
                    },
                }
            }
            if delivery_error.is_some() && pending.queued {
                // The submit key failed, so the working agent never received this prompt.
                pending.queued = false;
                pending.submit_receipt = false;
                pending.submitted_revision = None;
                if let Some(submission) = pending
                    .submission_id
                    .as_deref()
                    .and_then(|id| self.submission_mut(pending.pane, id))
                {
                    submission.steered = false;
                }
            }
            if pending.resolved && pending.delivery.is_none() {
                continue;
            }
            if pending.abandoned {
                if pending.settle_at.is_some() {
                    // The caller is gone or was answered before the submit key's receipt.
                    self.release_abandoned_reset(host, &pending);
                } else {
                    keep.push(pending);
                }
                continue;
            }
            let status = self.agent_status(host, pending.pane, claimed.get(&pending.pane).copied());
            let submission_result = pending
                .submission_id
                .as_deref()
                .filter(|_| pending.prompt.is_none())
                .and_then(|id| self.submission(pending.pane, id))
                .and_then(|submission| submission.result.as_ref());
            let mut outcome = match &status {
                _ if command_delivered => {
                    delivery_error = Some("Command sent to the agent. Acceptance and completion are not verified; check pane output for errors or dialogs. Available commands depend on the provider.".into());
                    Some(AgentOutcome::CommandSent)
                },
                _ if steered && !pending.abandoned => {
                    delivery_error = Some(STEERED_MESSAGE.into());
                    Some(AgentOutcome::Steered)
                },
                _ if pending.settle_at.is_some() => {
                    let outcome = reset::outcome(host, &pending, status.as_ref(), now);
                    if outcome == Some(AgentOutcome::CommandSent) {
                        delivery_error = Some(reset::SENT_MESSAGE.into());
                    }
                    outcome
                },
                _ if submission_result.is_some() => submission_result.map(|result| result.outcome),
                _ if delivery_error.is_some() => Some(AgentOutcome::Failed),
                _ if pending.command_enter_sent && pending.deadline.is_some_and(|d| now < d) => {
                    None
                },
                None if host.tab_for_pane(pending.pane).is_none() => {
                    Some(AgentOutcome::TargetClosed)
                },
                // The old conversation ended first. The new one may still start.
                None if pending.after_reset
                    && host.agent_process_matches(pending.pane, &pending.kind)
                    && pending.deadline.is_some_and(|deadline| now < deadline) =>
                {
                    None
                },
                None if !pending.session_ended => Some(AgentOutcome::TargetChanged),
                None if host
                    .pane_info(pending.pane)
                    .is_some_and(|info| info.process.exited) =>
                {
                    Some(AgentOutcome::Ok)
                },
                Some(status)
                    if status.agent.kind != pending.kind
                        || (pending.conversation.is_some()
                            && status.agent.session_id != pending.conversation) =>
                {
                    Some(AgentOutcome::TargetChanged)
                },
                Some(_)
                    if (pending.command || pending.prompt.is_some())
                        && host.agent_input_revision(pending.pane) != pending.input_revision =>
                {
                    Some(AgentOutcome::Interrupted)
                },
                Some(status)
                    if (pending.command || pending.prompt.is_some())
                        && (!status.prompt_supported
                            || !host.agent_process_matches(pending.pane, &pending.kind)) =>
                {
                    Some(AgentOutcome::StatusUnavailable)
                },
                Some(status) if status.agent.state == AgentState::Exited => Some(
                    if pending.prompt.is_none()
                        && pending.submission_id.is_none()
                        && pending.until == AgentState::Exited
                    {
                        AgentOutcome::Ok
                    } else {
                        AgentOutcome::TargetChanged
                    },
                ),
                Some(status)
                    if pending.prompt.is_none()
                        && pending.submission_id.is_none()
                        && status.status_available
                        && status.agent.state == pending.until
                        && (pending.until != AgentState::Idle
                            || (!self.background_pending(pending.pane)
                                && (!supports_prompt(&status.agent.kind)
                                    // A prompt replaces unconsumed input, so it must not hold
                                    // an idle wait that precedes automatic submission.
                                    || ((status.ready
                                        || (status.not_ready_reason
                                            == Some(NotReadyReason::UnconsumedInput)
                                            && self.prompt_replaces_input(
                                                host,
                                                pending.pane,
                                                status,
                                            )))
                                        && !taking_up.contains(&pending.pane))))) =>
                {
                    // The reply's message is the final text of the turn that made it idle.
                    if pending.until == AgentState::Idle {
                        delivery_error = self
                            .agent_lifecycle
                            .get(&pending.pane)
                            .and_then(|lifecycle| lifecycle.last_message.clone());
                    }
                    Some(AgentOutcome::Ok)
                },
                Some(status)
                    if pending.prompt.is_none()
                        && !pending.command
                        && status.status_available
                        && status.agent.is_waiting_on_a_person()
                        && !self
                            .agent_dialog_inputs
                            .get(&pending.pane)
                            .is_some_and(|input| {
                                !input.fresh_waiting
                                    && input.kind == status.agent.kind
                                    && input.conversation == status.agent.session_id
                            }) =>
                {
                    Some(AgentOutcome::NeedsInput)
                },
                _ if pending.deadline.is_some_and(|deadline| now >= deadline) => {
                    Some(if status.as_ref().is_some_and(|s| !s.status_available) {
                        AgentOutcome::StatusUnavailable
                    } else {
                        AgentOutcome::TimedOut
                    })
                },
                _ => None,
            };
            // Steering shares the PTY with running work. Its submit delay starts at
            // paste delivery and must not be extended by unrelated background output.
            let working = status.as_ref().is_some_and(|status| {
                status.agent.state == AgentState::Busy && pending.mid_turn.accepted()
            });
            if working && pending.enter_at.is_some() && !pending.clear {
                pending.steering = true;
            }
            if pending.kind == "claude"
                && !pending.steering
                && let (Some(enter), Some(output)) =
                    (pending.enter_at, host.last_output(pending.pane))
            {
                pending.enter_at = Some(enter.max(output + Duration::from_millis(100)));
            }
            if status.is_none() && pending.after_reset && pending.enter_at.is_some() {
                // Between two conversations. Press the submit key once the new one starts.
                pending.enter_at = Some(now + pending.submit_delay.max(Duration::from_millis(50)));
            }
            if outcome.is_none() && pending.enter_at.is_some_and(|enter| now >= enter) {
                pending.enter_at = None;
                if pending.command
                    || pending
                        .prompt
                        .as_ref()
                        .is_some_and(|prompt| !prompt.acknowledged())
                {
                    // A dialog that opened after the text was typed must not be answered.
                    let editor_open_in_wait = pending.waiting_report.is_some()
                        && pending.waiting_report
                            == self
                                .agent_lifecycle
                                .get(&pending.pane)
                                .map(|lifecycle| lifecycle.last_report)
                        && crate::providers::visible_composer(host, pending.pane, &pending.kind);
                    let mid_turn = status.as_ref().is_some_and(|status| {
                        (working && !pending.clear)
                            // The agent has a turn, or queued text to take up first, although
                            // it reports idle.
                            || (pending.mid_turn.declared()
                                && status.agent.state == AgentState::Idle
                                && behind_idle.contains(&pending.pane))
                            || (status.agent.state == AgentState::Waiting && editor_open_in_wait)
                    });
                    if status
                        .as_ref()
                        .is_none_or(|status| status.agent.state != AgentState::Idle && !mid_turn)
                        || (Provider::for_kind(&pending.kind).reports_before_conversation()
                            && pending.conversation.is_none()
                            && !providers::startup_composer(
                                host,
                                pending.pane,
                                &pending.kind,
                                false,
                            ))
                    {
                        outcome = Some(AgentOutcome::Interrupted);
                    } else {
                        let submit = if pending.command {
                            let (tx, rx) = tokio::sync::oneshot::channel();
                            pending.delivery = Some(rx);
                            pending.command_enter_sent = true;
                            host.write_key(
                                pending.pane,
                                pending.submit_key.clone(),
                                Some(yinz_bus::route::NotificationEnd::new(tx)),
                            )
                        } else {
                            pending.queued = mid_turn;
                            if mid_turn {
                                pending.beside_turn = self
                                    .agent_lifecycle
                                    .get(&pending.pane)
                                    .and_then(|lifecycle| lifecycle.closeout_turn.clone());
                            }
                            let receipt = (pending.declared_reset
                                || (mid_turn && pending.accept_steered && !pending.wait))
                                .then(|| {
                                    let (tx, rx) = tokio::sync::oneshot::channel();
                                    pending.delivery = Some(rx);
                                    pending.submit_receipt = true;
                                    yinz_bus::route::NotificationEnd::new(tx)
                                });
                            host.write_key(pending.pane, pending.submit_key.clone(), receipt)
                        };
                        match submit {
                            Err(error) => {
                                // The text is still in the editor; nothing was submitted.
                                pending.queued = false;
                                if std::mem::take(&mut pending.submit_receipt) {
                                    pending.delivery = None;
                                }
                                delivery_error = Some(error.to_string());
                                outcome = Some(AgentOutcome::Failed);
                            },
                            _ => {
                                let revision = host.agent_input_revision(pending.pane);
                                advances.push((pending.pane, pending.input_revision, revision));
                                pending.input_revision = revision;
                                pending.submitted_revision = Some(revision);
                                if pending.queued
                                    && let Some(submission) = pending
                                        .submission_id
                                        .clone()
                                        .as_deref()
                                        .and_then(|id| self.submission_mut(pending.pane, id))
                                {
                                    submission.steered = true;
                                }
                                pending.last_write_at = Some(
                                    host.agent_input_at(pending.pane)
                                        .unwrap_or_else(Instant::now),
                                );
                                if pending.clear
                                    && let (Some(conversation), Some(deadline)) =
                                        (&pending.conversation, pending.deadline)
                                {
                                    self.agent_clear_inputs.insert(
                                        pending.pane,
                                        ClearInput {
                                            kind: pending.kind.clone(),
                                            conversation: conversation.clone(),
                                            input_revision: pending.input_revision,
                                            deadline,
                                            session_ended: false,
                                            declared: pending.declared_reset,
                                        },
                                    );
                                }
                            },
                        }
                    }
                }
            }
            if let Some(outcome) = outcome {
                if outcome == AgentOutcome::CommandSent {
                    self.note_declared_reset(host, &pending);
                }
                if pending.clear
                    && matches!(
                        outcome,
                        AgentOutcome::Failed
                            | AgentOutcome::TimedOut
                            | AgentOutcome::StatusUnavailable
                    )
                {
                    self.agent_clear_inputs.remove(&pending.pane);
                }
                let retain_claim = pending.prompt.is_some()
                    && matches!(
                        outcome,
                        AgentOutcome::TimedOut
                            | AgentOutcome::StatusUnavailable
                            | AgentOutcome::Interrupted
                            | AgentOutcome::Failed
                    );
                if retain_claim {
                    pending.blocks_steering = outcome != AgentOutcome::TimedOut;
                }
                self.finish_agent_control(
                    host,
                    &pending,
                    outcome,
                    delivery_error,
                    if retain_claim {
                        pending.not_ready_reason()
                    } else if pending.prompt.is_none() {
                        claimed.get(&pending.pane).copied()
                    } else {
                        None
                    },
                );
                if outcome == AgentOutcome::Steered {
                    // The caller is answered. The claim only credits a late acknowledgement
                    // to this submission, and ends once the agent settles.
                    pending.client = None;
                    pending.deadline = None;
                    pending.abandoned = true;
                    pending.superseded = true;
                    pending.abandon = Some(outcome);
                    keep.push(pending);
                } else if retain_claim {
                    // Ending the wait cannot recall input already sent to the agent, including
                    // input followed by a manual key. Keep the claim until its lifecycle ends:
                    // otherwise an identical retry could accept the first prompt's late hook.
                    // An unacknowledged claim also ends when the agent provably settles
                    // past it, when a prompt with different text supersedes it, or when
                    // it is discarded; identical text is refused while it remains.
                    pending.abandon(
                        outcome,
                        outcome != AgentOutcome::TimedOut,
                        "observation ended before resolution",
                    );
                    keep.push(pending);
                }
            } else {
                if pending.conversation.is_none() {
                    pending.conversation = self
                        .agent_status(host, pending.pane, None)
                        .and_then(|s| s.agent.session_id);
                    // Muse can announce its first conversation before acknowledging the
                    // prompt. The receipt must accept that pin as soon as the observer does.
                    self.record_submission(&pending, None);
                }
                keep.push(pending);
            }
        }
        self.agent_controls = keep;
        for (pane, from, to) in advances {
            self.advance_prompt_observers(pane, from, to);
        }
        self.prune_agent_submissions(&self.protected_submissions());
    }

    pub(in crate::controller) fn correlate_agent_submissions(
        &mut self,
        host: &impl AgentHost,
        event: &AgentEvent,
        hook: Option<&AgentHook>,
    ) -> bool {
        let pane = PaneId::Terminal(event.pane_id);
        let parent = hook.is_some_and(|hook| !hook.is_worker());
        // Passive observations and matching shutdown preserve facts; actual activity invalidates them.
        let frozen_shutdown = event.kind == "claude"
            && event.hook == "SessionEnd"
            && parent
            && self
                .closed_agent_submissions
                .iter()
                .any(|(_, proof, revision, source)| {
                    // Match the live source-admission contract for older reporters.
                    // An explicitly different process cannot reuse the snapshot.
                    let same_source = hook
                        .and_then(|h| h.claude().and_then(|claude| claude.notification_evidence()))
                        .and_then(|e| e.source.as_ref())
                        .is_none_or(|incoming| source.as_ref().is_none_or(|old| old == incoming));
                    proof.pane_id == pane
                        && *revision == host.agent_input_revision(pane)
                        && proof.kind == event.kind
                        && event.session_id.as_deref() == Some(proof.conversation_id.as_str())
                        && same_source
                });
        if !passive_claude_permission(event, hook)
            && !frozen_shutdown
            && !hook.is_some_and(|hook| {
                hook.hook_event_name() == "Stop"
                    && hook.claude().and_then(|claude| claude.answered.value()) == Some(true)
                    && hook.claude().and_then(|claude| claude.background.value()) == Some(false)
                    && self
                        .agent_terminal_claims
                        .get(&pane)
                        .is_none_or(|(_, _, prompt)| hook.prompt_id() == Some(prompt))
            })
        {
            self.agent_terminal_claims.remove(&pane);
            self.closed_agent_submissions
                .retain(|(_, proof, _, _)| proof.pane_id != pane);
        }
        let mut terminal_claim = None;
        let mut completed = false;
        let claude_claims: Vec<_> = self
            .agent_controls
            .iter()
            .filter(|pending| pending.pane == pane && pending.kind == "claude")
            .filter_map(|pending| {
                pending
                    .not_ready_reason()
                    .map(|reason| (pending.submission_id.clone(), reason))
            })
            .collect();
        // A superseded claim and the prompt admitted past it each own only their own submit:
        // the other's acceptance is neither a mismatch nor an interruption for them.
        // Claude repeats a hook once per registration, with the identity its first copy had.
        // Text that steers a turn also carries that turn's identity, so only the same text
        // counts as a repeat.
        let repeated = hook.is_some_and(|hook| {
            Provider::for_kind(&event.kind).identifies_turn_by_prompt_id()
                && self.agent_controls.iter().any(|pending| {
                    pending.pane == pane
                        && pending.prompt.as_ref().is_some_and(|prompt| {
                            prompt.acknowledges(hook) && prompt.matches_submission(hook)
                        })
                })
        });
        let submit_owner = hook
            .filter(|hook| parent && hook.hook_event_name() == "UserPromptSubmit" && !repeated)
            .and_then(|hook| {
                self.agent_controls
                    .iter()
                    .filter(|pending| pending.pane == pane && pending.may_acknowledge(hook))
                    // The oldest match, but a steer nobody acknowledged must not take the
                    // turn of the same text sent once the agent was idle.
                    .min_by_key(|pending| pending.queued)
                    .map(|pending| {
                        (
                            pending.submission_id.clone(),
                            pending.superseded || pending.queued,
                            pending.queued,
                        )
                    })
            });
        let mut keep = Vec::new();
        // Capture waiters before taking the controls; result recording must not evict
        // their submissions before refresh_agent_controls delivers the results.
        let protected = self.protected_submissions();
        for mut pending in std::mem::take(&mut self.agent_controls) {
            if pending.pane != pane || pending.command {
                keep.push(pending);
                continue;
            }
            // A declared reset is answered by a conversation change or its own delivery. Other
            // reports say nothing about it.
            if pending.declared_reset
                && !(parent
                    && match event.hook.as_str() {
                        "SessionStart" => pending.conversation != event.session_id,
                        "SessionEnd" => pending.conversation == event.session_id,
                        _ => false,
                    })
            {
                keep.push(pending);
                continue;
            }
            // The declared reset before this prompt ended the old conversation. The prompt waits
            // for the next one.
            if parent
                && event.hook == "SessionEnd"
                && event.session_id == pending.conversation
                && pending.can_move()
            {
                keep.push(pending);
                continue;
            }
            // A later turn proves that the agent left this one, whose result is already
            // recorded. Keeping the claim would leave the agent unresolved for good.
            if parent
                && event.hook == "UserPromptSubmit"
                && pending.abandoned
                && pending.delivery.is_none()
                && pending.prompt.as_ref().is_some_and(|prompt| {
                    prompt.acknowledged() && hook.is_some_and(|hook| !prompt.acknowledges(hook))
                })
                && pending
                    .submission_id
                    .as_deref()
                    .and_then(|id| self.submission(pane, id))
                    .is_some_and(|submission| submission.result.is_some())
            {
                continue;
            }
            // Queued text is taken up in order: only the oldest match owns a submit, and a
            // submit that belongs to nobody was typed by a person or merged by the provider.
            // Neither that nor a command reported under an accepted turn's own identity
            // replaces the turn.
            if parent
                && event.hook == "UserPromptSubmit"
                && pending.prompt.as_ref().is_some_and(|prompt| {
                    if prompt.acknowledged() {
                        submit_owner.as_ref().is_some_and(|(owner, _, queued)| {
                            *queued && *owner != pending.submission_id
                        }) || (pending.mid_turn.accepted()
                            && hook.is_some_and(|hook| prompt.acknowledges(hook)))
                    } else {
                        pending.queued
                            && submit_owner
                                .as_ref()
                                .is_none_or(|(owner, _, _)| *owner != pending.submission_id)
                    }
                })
            {
                if pending.mid_turn.queues() && pending.awaits_take_up() {
                    // This turn is not the prompt's, however often it is reported.
                    if let Some(turn) = hook.and_then(AgentHook::turn_id) {
                        pending.beside_turn = Some(turn.to_owned());
                    }
                }
                keep.push(pending);
                continue;
            }
            if let (Some((owner, owner_superseded, _)), Some(hook)) = (&submit_owner, hook)
                && *owner != pending.submission_id
                && (*owner_superseded || pending.superseded)
                && pending.prompt.as_ref().is_some_and(|prompt| {
                    !prompt.acknowledged() && !prompt.matches_submission(hook)
                })
            {
                log::info!(
                    "agent prompt submit belongs to another claim: pane={pane} submission={:?} owner={owner:?}",
                    pending.submission_id
                );
                keep.push(pending);
                continue;
            }
            if parent
                && event.hook == "SessionEnd"
                && event.kind == pending.kind
                && pending.conversation.is_some()
                && pending.conversation == event.session_id
                && hook
                    .as_ref()
                    .is_some_and(|hook| Some(hook.session_id()) == pending.conversation.as_deref())
                && pending.prompt.is_none()
                && pending.until == AgentState::Exited
            {
                // SessionEnd clears the record before the process exits. Only this waiter
                // may survive that gap; the pane's exit flag still confirms termination.
                pending.session_ended = true;
            }
            let other_claim = claude_claims
                .iter()
                .find(|(id, _)| *id != pending.submission_id)
                .map(|(_, reason)| *reason);
            let outcome = if parent
                && event.hook == "SessionStart"
                && hook
                    .as_ref()
                    .is_none_or(|hook| hook.source() != Some("compact"))
                && pending.conversation.is_some()
                // The same conversation can start more than once: Codex announces it when the UI
                // selects it and again when its first turn starts, and Claude repeats every hook
                // once per hook registration. Before a turn is accepted, only another
                // conversation retargets.
                && (pending.conversation != event.session_id
                    || pending
                        .prompt
                        .as_ref()
                        .is_some_and(|prompt| prompt.acknowledged()))
            {
                Some(AgentOutcome::TargetChanged)
            } else {
                pending
                    .prompt
                    .as_mut()
                    .and_then(|prompt| prompt.observe(event, hook))
            };
            completed |= outcome == Some(AgentOutcome::Completed);
            if outcome == Some(AgentOutcome::Completed)
                && parent
                && hook.is_some_and(|hook| {
                    hook.claude().and_then(|claude| claude.answered.value()) == Some(true)
                        && hook.claude().and_then(|claude| claude.background.value()) == Some(false)
                })
                && let (Some(id), Some(prompt_id)) = (
                    pending.submission_id.clone(),
                    hook.and_then(|hook| hook.prompt_id().map(str::to_owned)),
                )
            {
                terminal_claim = Some((pending.input_revision, id, prompt_id));
            }
            if outcome == Some(AgentOutcome::Submitted) && pending.conversation.is_none() {
                pending.conversation = event.session_id.clone();
            }
            let positive_interrupt = outcome == Some(AgentOutcome::Interrupted)
                && (event.hook == "Interrupt"
                    || (event.kind == "claude"
                        && hook.is_some_and(AgentHook::is_claude_interruption)));
            let interrupted = positive_interrupt.then(|| SubmissionResult {
                outcome: AgentOutcome::Interrupted,
                message: Some(
                    format!(
                        "{} The turn was interrupted.",
                        event.last_message.as_deref().unwrap_or_default()
                    )
                    .trim()
                    .to_owned(),
                ),
                background: false,
            });
            self.record_submission(&pending, interrupted);
            match outcome {
                Some(AgentOutcome::Submitted) => {
                    pending.enter_at = None;
                    if !pending.wait {
                        self.finish_agent_control(
                            host,
                            &pending,
                            AgentOutcome::Submitted,
                            None,
                            pending.not_ready_reason().or(other_claim),
                        );
                        pending.client = None;
                    }
                    keep.push(pending);
                },
                Some(outcome) => {
                    pending.resolved =
                        matches!(outcome, AgentOutcome::Completed | AgentOutcome::Failed)
                            || (positive_interrupt && event.hook == "Stop");
                    let retain_claim = pending.delivery.is_some()
                        || (!pending.resolved
                            && matches!(
                                outcome,
                                AgentOutcome::Interrupted
                                    | AgentOutcome::StatusUnavailable
                                    | AgentOutcome::NeedsInput
                            ));
                    let message = if positive_interrupt {
                        Some(
                            format!(
                                "{} The turn was interrupted.",
                                event.last_message.as_deref().unwrap_or_default()
                            )
                            .trim()
                            .to_owned(),
                        )
                    } else {
                        event.last_message.clone()
                    };
                    if retain_claim {
                        pending.blocks_steering = outcome != AgentOutcome::NeedsInput;
                    }
                    self.finish_agent_control(
                        host,
                        &pending,
                        outcome,
                        message,
                        retain_claim
                            .then(|| pending.not_ready_reason())
                            .flatten()
                            .or(other_claim),
                    );
                    if !pending.resolved
                        && matches!(
                            outcome,
                            AgentOutcome::Interrupted
                                | AgentOutcome::StatusUnavailable
                                | AgentOutcome::NeedsInput
                        )
                    {
                        pending.abandon(
                            outcome,
                            outcome != AgentOutcome::NeedsInput,
                            "provider hook left the turn unresolved",
                        );
                        keep.push(pending);
                    } else if pending.delivery.is_some() && pending.resolved {
                        pending.abandon(outcome, true, "resolved with a write still in flight");
                        keep.push(pending);
                    }
                },
                None => keep.push(pending),
            }
        }
        self.agent_controls = keep;
        if let Some(claim) = terminal_claim {
            self.agent_terminal_claims.insert(pane, claim);
        }
        self.prune_agent_submissions(&protected);
        completed
    }

    pub(in crate::controller) fn correlate_recovered_claude_submit(
        &mut self,
        host: &impl AgentHost,
        event: &AgentEvent,
        hook: &AgentHook,
    ) {
        let pane = PaneId::Terminal(event.pane_id);
        let Some(turn) = self
            .agent_lifecycle
            .get_mut(&pane)
            .filter(|l| l.kind == "claude" && l.conversation == hook.session_id())
            .and_then(|l| {
                hook.prompt_id()
                    .and_then(|id| l.claude.activity.turns.get_mut(id))
            })
            .filter(|turn| turn.awaiting_native_submit)
        else {
            return;
        };
        turn.awaiting_native_submit = false;
        if let Some(revision) = self
            .agent_controls
            .iter()
            .find(|pending| {
                pending.pane == pane
                    && pending.kind == event.kind
                    && pending
                        .prompt
                        .as_ref()
                        .is_some_and(|prompt| prompt.matches_submission(hook))
            })
            .map(|pending| pending.input_revision)
            && let Some(lifecycle) = self.agent_lifecycle.get_mut(&pane)
        {
            // Never roll consumption back over a newer accepted input.
            lifecycle.input_revision = Some(
                lifecycle
                    .input_revision
                    .map_or(revision, |old| old.max(revision)),
            );
        }
        self.correlate_agent_submissions(host, event, Some(hook));
    }

    pub fn detach_agent_controls(&mut self, host: &impl AgentHost, client: ClientId) {
        self.detach_parked(client);
        self.detach_web_terminal_waits(client);
        for operation in self.agent_draft_clears.values_mut() {
            if matches!(operation.client, Some(Reply::Client(id)) if id == client) {
                operation.client = None;
                operation.failure = Some((AgentOutcome::Interrupted, "caller disconnected".into()));
            }
        }
        for mut pending in std::mem::take(&mut self.agent_controls) {
            if matches!(pending.client, Some(Reply::Client(id)) if id == client) {
                pending.client = None;
                if pending.prompt.is_none() {
                    continue;
                }
                if pending
                    .prompt
                    .as_ref()
                    .is_some_and(|prompt| !prompt.acknowledged())
                    && (pending.delivery.is_some() || pending.enter_at.is_some())
                {
                    self.finish_agent_control(
                        host,
                        &pending,
                        AgentOutcome::Interrupted,
                        Some("caller disconnected before submission".into()),
                        pending.not_ready_reason(),
                    );
                    pending.abandon(AgentOutcome::Interrupted, true, "caller disconnected");
                }
            }
            self.agent_controls.push(pending);
        }
        self.prune_agent_submissions(&self.protected_submissions());
    }
}

impl super::AgentController {
    pub(super) fn wait_for_turn(
        &mut self,
        host: &impl AgentHost,
        pane: PaneId,
        client: Reply,
        now: Instant,
        submission_id: String,
        timeout_ms: u64,
        expected_session_id: Option<String>,
    ) -> Option<Completion> {
        if let Err(message) = validate_submission_id(&submission_id) {
            self.reject_control(
                host,
                &client,
                pane,
                Some(submission_id.as_str()),
                AgentOutcome::Rejected,
                message,
            );
            return None;
        }
        let Some(submission) = self.submission(pane, &submission_id) else {
            let mut result = self.agent_result(host, pane, AgentOutcome::StatusUnavailable,
        Some("submission is unknown or no longer retained; inspect the pane before retrying any prompt".into()));
            result.submission_id = Some(submission_id);
            self.agent_reply(host, &client, result);
            return None;
        };
        if expected_session_id.is_some() && expected_session_id != submission.conversation {
            self.reject_control(
                host,
                &client,
                pane,
                Some(submission_id.as_str()),
                AgentOutcome::TargetChanged,
                "submission belongs to a different conversation",
            );
            return None;
        }
        let Some(deadline) = deadline(now, timeout_ms) else {
            self.reject_control(
                host,
                &client,
                pane,
                Some(submission_id.as_str()),
                AgentOutcome::Rejected,
                "timeout must be between 1ms and 24h",
            );
            return None;
        };
        self.agent_controls.push(Pending {
            client: Some(client.clone()),
            pane,
            kind: submission.kind.clone(),
            conversation: submission.conversation.clone(),
            deadline: Some(deadline),
            input_revision: host.agent_input_revision(pane),
            prompt: None,
            command: false,
            command_enter_sent: false,
            submission_id: Some(submission_id),
            clear: false,
            steering: false,
            wait: true,
            until: AgentState::Idle,
            session_ended: false,
            abandoned: false,
            blocks_steering: false,
            resolved: false,
            delivery: None,
            enter_at: None,
            submit_key: KeyWithModifier::new(BareKey::Enter),
            submit_delay: Duration::ZERO,
            last_write_at: None,
            superseded: false,
            abandon: None,
            accept_steered: false,
            queued: false,
            submit_receipt: false,
            waiting_report: None,
            command_resets: false,
            declared_reset: false,
            settle_at: None,
            after_reset: false,
            mid_turn: MidTurn::Refused,
            beside_turn: None,
            submitted_revision: None,
        });
        Some(Completion::Refresh)
    }

    pub(super) fn wait_for_state(
        &mut self,
        host: &impl AgentHost,
        pane: PaneId,
        client: Reply,
        status: AgentStatus,
        now: Instant,
        until: AgentState,
        timeout_ms: u64,
    ) -> Option<Completion> {
        let Some(deadline) = deadline(now, timeout_ms) else {
            self.reject_control(
                host,
                &client,
                pane,
                None,
                AgentOutcome::Rejected,
                "timeout must be between 1ms and 24h",
            );
            return None;
        };
        self.agent_controls.push(Pending {
            client: Some(client.clone()),
            pane,
            kind: status.agent.kind,
            conversation: status.agent.session_id,
            deadline: Some(deadline),
            input_revision: host.agent_input_revision(pane),
            prompt: None,
            command: false,
            command_enter_sent: false,
            submission_id: None,
            clear: false,
            steering: false,
            wait: true,
            until,
            session_ended: false,
            abandoned: false,
            blocks_steering: false,
            resolved: false,
            delivery: None,
            enter_at: None,
            submit_key: KeyWithModifier::new(BareKey::Enter),
            submit_delay: Duration::ZERO,
            last_write_at: None,
            superseded: false,
            abandon: None,
            accept_steered: false,
            queued: false,
            submit_receipt: false,
            waiting_report: None,
            command_resets: false,
            declared_reset: false,
            settle_at: None,
            after_reset: false,
            mid_turn: MidTurn::Refused,
            beside_turn: None,
            submitted_revision: None,
        });
        Some(Completion::Refresh)
    }
}
