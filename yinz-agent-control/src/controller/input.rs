use super::*;

impl super::AgentController {
    pub(in crate::controller) fn deliver_agent_prompt(
        &mut self,
        host: &mut impl AgentHost,
        mut pending: Pending,
        prefix: Vec<u8>,
        paste: Vec<u8>,
    ) {
        let pane = pending.pane;
        // Mark the attempt before any write, including a typed prefix. Even a failed
        // write may have delivered bytes and must never become non-delivery evidence.
        if let Some(submission) = pending
            .submission_id
            .as_deref()
            .and_then(|id| self.submission_mut(pane, id))
        {
            submission.prompt_delivery = Some(PromptDelivery::Started);
        }
        let previous_revision = host.agent_input_revision(pane);
        let kind = pending.kind.clone();
        let command = pending.command;
        let (tx, rx) = tokio::sync::oneshot::channel();
        pending.delivery = Some(rx);
        self.agent_controls.push(pending);
        // Codex reads quickly typed text followed by a paste as one burst, and an empty
        // paste there discards the typed command, so a bare command is only typed.
        let result = if command {
            host.write_command(
                pane,
                prefix,
                paste,
                yinz_bus::route::NotificationEnd::new(tx),
            )
        } else if paste.is_empty() && Provider::for_kind(&kind).type_empty_paste() {
            host.write_bytes(
                pane,
                prefix,
                Some(yinz_bus::route::NotificationEnd::new(tx)),
            )
        } else {
            let typed = (!prefix.is_empty()).then(|| host.write_bytes(pane, prefix, None));
            match typed {
                Some(Err(error)) => Err(error),
                _ => host.paste(pane, paste, Some(yinz_bus::route::NotificationEnd::new(tx))),
            }
        };
        let revision = host.agent_input_revision(pane);
        self.advance_prompt_observers(pane, previous_revision, revision);
        // Even a failed write may have delivered bytes, so it still dates the claim.
        let written = host.agent_input_at(pane).unwrap_or_else(Instant::now);
        if let Some(pending) = self.agent_controls.last_mut() {
            pending.input_revision = revision;
            pending.last_write_at = Some(written);
        }
        if let Err(error) = result {
            let Some(mut pending) = self.agent_controls.pop() else {
                return;
            };
            self.finish_agent_control(
                host,
                &pending,
                AgentOutcome::Failed,
                Some(error.to_string()),
                pending.not_ready_reason(),
            );
            pending.abandon(AgentOutcome::Failed, true, "prompt write failed");
            self.agent_controls.push(pending);
        }
    }

    pub(in crate::controller) fn start_draft_clear(
        &mut self,
        host: &mut impl AgentHost,
        pane: PaneId,
        status: AgentStatus,
        client: Reply,
        request: AgentRequest,
        now: Instant,
    ) {
        let AgentRequest::ClearDraft {
            expected_session_id,
            input_revision,
            confirm_discard,
            interrupted,
            timeout_ms,
            ..
        } = request
        else {
            return;
        };
        let provider = Provider::for_kind(&status.agent.kind);
        let plugin = provider == Provider::Other;
        let refusal = if !confirm_discard || expected_session_id.is_empty() {
            Some("clearing requires --conversation and --confirm-discard")
        } else if input_revision != host.agent_input_revision(pane) {
            Some("input revision changed; inspect the draft and obtain fresh discard authorization")
        } else if !(1..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
            Some("timeout must be between 1ms and 24h")
        } else if plugin && composer::plugin_clear_key(&status.agent.kind).is_none() {
            Some("provider has no input settings, so Yinz knows no key that clears its composer; clear it manually")
        } else if !status.prompt_supported {
            Some("clearing requires a managed live agent with terminal input and bracketed paste enabled")
        } else if plugin && !self.composer_reported(pane, &status.agent) {
            Some("the agent's hook has not reported its composer in this conversation, so clearing could not be verified; update the hook, or clear the composer manually and use recover --confirm-empty")
        } else if !plugin && !provider.supports_draft_clear() {
            Some("provider does not support clearing; clear the composer manually, then use recover --confirm-empty")
        } else if self.parked_on(pane)
            || self.agent_controls.iter().any(|pending| {
                pending.pane == pane
                    && pending.prompt.is_some()
                    && (!pending.abandoned || pending.delivery.is_some())
            })
        {
            Some("a submission or paste write is still in flight")
        } else if status.background || self.background_pending(pane) {
            Some("background work is still running")
        } else if plugin && !interrupted && self.turn_behind_idle(pane, now) {
            // Its clear key could interrupt that turn.
            Some("the agent reports idle but may still run a turn or take up a prompt; wait for it, or add --interrupted after verifying that work stopped")
        } else if host
            .agent_input_at(pane)
            .is_some_and(|at| now.saturating_duration_since(at) < RECOVER_QUIET)
        {
            Some("clearing requires three seconds without terminal input; inspect again before retrying")
        } else if host
            .agent_input_at(pane)
            .is_some_and(|at| host.last_output(pane).is_none_or(|output| output <= at))
        {
            Some("no fresh composer output after the latest input; inspect again before retrying")
        } else if status.agent.state != AgentState::Idle
            && (!interrupted
                || !matches!(status.agent.state, AgentState::Busy | AgentState::Waiting))
        {
            Some("clearing requires idle state, or --interrupted after verifying that work stopped")
        } else if status.agent.state != AgentState::Idle
            && !self.agent_lifecycle.get(&pane).is_some_and(|lifecycle| {
                host.agent_input_at(pane)
                    .is_some_and(|at| at > lifecycle.last_report)
            })
        {
            Some("interrupted recovery requires input after the last lifecycle report and three seconds of quiet")
        } else {
            None
        };
        if let Some(message) = refusal {
            self.agent_reply(
                host,
                &client,
                self.agent_result(host, pane, AgentOutcome::Rejected, Some(message.into())),
            );
            return;
        }
        if !plugin && providers::draft_composer(host, pane, &status.agent.kind).is_none() {
            self.agent_reply(host, &client, self.agent_result(host, pane, AgentOutcome::Rejected, Some("unsupported or hidden composer layout; inspect and clear manually, then use recover --confirm-empty".into())));
            return;
        }
        self.begin_draft_clear(
            host,
            pane,
            status.agent,
            client,
            now,
            now + Duration::from_millis(timeout_ms),
            None,
        );
    }

    pub(in crate::controller) fn begin_draft_clear(
        &mut self,
        host: &mut impl AgentHost,
        pane: PaneId,
        agent: AgentInfo,
        client: Reply,
        now: Instant,
        deadline: Instant,
        prompt: Option<(Pending, Vec<u8>, Vec<u8>, KeyWithModifier)>,
    ) {
        let (prompt, stage, marker_required) =
            if let Some((pending, prefix, paste, clear_key)) = prompt {
                (
                    Some((pending, prefix, paste)),
                    DraftStage::PromptMarker {
                        clear_key,
                        since: None,
                    },
                    true,
                )
            } else if let Some(clear_key) = composer::plugin_clear_key(&agent.kind) {
                (
                    None,
                    DraftStage::PluginMarker {
                        clear_key,
                        reported: false,
                    },
                    true,
                )
            } else {
                let Some(composer) = providers::draft_composer(host, pane, &agent.kind) else {
                    return;
                };
                (
                    None,
                    if composer.empty {
                        DraftStage::Empty { since: Some(now) }
                    } else {
                        DraftStage::Marker
                    },
                    !composer.empty,
                )
            };
        let consumed = self.input_consumed(host, pane, &agent);
        let Some(lifecycle) = self.agent_lifecycle.get(&pane) else {
            return;
        };
        let mut operation = DraftClear {
            client: Some(client),
            agent,
            revision: host.agent_input_revision(pane),
            report: Some(lifecycle.last_report),
            after_reset: false,
            deadline,
            // Automatic replacement never verifies the marker, so keep it out of prompt text.
            marker: if prompt.is_some() {
                " ".into()
            } else {
                format!("yz{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
            },
            stage,
            wrote_at: None,
            delivery: None,
            failure: None,
            prompt,
            consumed,
        };
        if let Some(lifecycle) = self.agent_lifecycle.get_mut(&pane) {
            lifecycle.input_revision = None;
        }
        if marker_required {
            let bytes = format!("\x1b[200~{}\x1b[201~", operation.marker).into_bytes();
            self.write_draft_stage(host, pane, &mut operation, None, bytes, now);
        }
        self.agent_draft_clears.insert(pane, operation);
    }

    pub(in crate::controller) fn write_draft_stage(
        &mut self,
        host: &mut impl AgentHost,
        pane: PaneId,
        operation: &mut DraftClear,
        key: Option<KeyWithModifier>,
        bytes: Vec<u8>,
        now: Instant,
    ) {
        let previous_revision = operation.revision;
        let (tx, rx) = tokio::sync::oneshot::channel();
        operation.delivery = Some(rx);
        operation.wrote_at = Some(now);
        let completion = Some(yinz_bus::route::NotificationEnd::new(tx));
        let result = if let Some(key) = key {
            host.write_key(pane, key, completion)
        } else {
            host.write_bytes(pane, bytes, completion)
        };
        if let Err(error) = result {
            operation.failure = Some((AgentOutcome::Failed, error.to_string()));
        }
        operation.revision = host.agent_input_revision(pane);
        // Queued claims outlive the turn they steered, so preparation for an idle agent must
        // not look like someone else's input to them either.
        if operation.prompt.is_some() {
            self.advance_prompt_observers(pane, previous_revision, operation.revision);
        }
    }

    pub(in crate::controller) fn prompt_replaces_input(
        &self,
        host: &impl AgentHost,
        pane: PaneId,
        status: &AgentStatus,
    ) -> bool {
        !(Provider::for_kind(&status.agent.kind).reports_before_conversation()
            && status.agent.session_id.is_none()
            && !providers::startup_composer(host, pane, &status.agent.kind, false))
    }
}

impl super::AgentController {
    pub(super) fn verify_agent_input(
        &self,
        host: &impl AgentHost,
        pane: PaneId,
        status: &AgentStatus,
    ) -> Result<(bool, bool), (AgentOutcome, &'static str)> {
        let provisional = self.provisional(pane, &status.agent);
        let startup = provisional
            || (supports_prompt(&status.agent.kind) && status.agent.source == AgentSource::Spawned);
        if !(status.status_available || startup)
            || !host.agent_process_matches(pane, &status.agent.kind)
        {
            return Err((
                AgentOutcome::StatusUnavailable,
                "cannot verify a live agent process",
            ));
        }
        if !host.agent_input_enabled(pane) {
            return Err((AgentOutcome::Rejected, "agent terminal input is disabled"));
        }
        if status.agent.state == AgentState::Exited
            || host
                .pane_info(pane)
                .is_none_or(|info| info.process.is_held || info.process.exited)
        {
            return Err((AgentOutcome::TargetChanged, "agent process has exited"));
        }
        Ok((startup, provisional))
    }

    pub(super) fn write_verified_input<H: AgentHost>(
        &mut self,
        host: &mut H,
        pane: PaneId,
        status: &AgentStatus,
        (startup, provisional): (bool, bool),
        write: impl FnOnce(&mut H) -> yinz_runtime::errors::prelude::Result<()>,
    ) -> yinz_runtime::errors::prelude::Result<()> {
        let revision = host.agent_input_revision(pane);
        let pre_submit_dialog = self.pi_pre_submit_dialog(pane, &status.agent);
        // Text submitted to a working agent left the editor, whether or not it was taken up yet.
        let steered = self.agent_controls.iter().any(|pending| {
            pending.pane == pane
                && pending.awaits_take_up()
                && pending.emptied_editor_at() == Some(revision)
        });
        let dialog = ((startup
            && !(provisional
                && providers::startup_composer(host, pane, &status.agent.kind, false)))
            || status.agent.state == AgentState::Waiting)
            && (self
                .agent_lifecycle
                .get(&pane)
                .is_some_and(|lifecycle| lifecycle.input_revision == Some(revision))
                || (startup && revision == 0)
                || pre_submit_dialog
                || steered
                || self.agent_dialog_inputs.get(&pane).is_some_and(|input| {
                    input.kind == status.agent.kind
                        && input.conversation == status.agent.session_id
                        && input.input_revision == revision
                }))
            && !self.agent_controls.iter().any(|pending| {
                pending.pane == pane
                    && pending.prompt.as_ref().is_some_and(|prompt| {
                        (!prompt.acknowledged() && !pre_submit_dialog && !pending.queued)
                            || pending.delivery.is_some()
                            || pending.enter_at.is_some()
                            || pending.input_revision != revision
                            || pending.kind != status.agent.kind
                            || pending.conversation != status.agent.session_id
                    })
            });
        if let Err(error) = write(host) {
            self.agent_dialog_inputs.remove(&pane);
            return Err(error);
        }
        let input_revision = host.agent_input_revision(pane);
        if dialog && input_revision > revision {
            self.agent_dialog_inputs.insert(
                pane,
                DialogInput {
                    kind: status.agent.kind.clone(),
                    conversation: status.agent.session_id.clone(),
                    input_revision,
                    startup,
                    fresh_waiting: false,
                },
            );
            // Dialog answers preserve the pending prompt, including Pi dialogs
            // before submission. The checks above exclude incomplete delivery
            // and intervening manual input.
            for pending in &mut self.agent_controls {
                if pending.pane == pane && pending.prompt.is_some() {
                    pending.input_revision = input_revision;
                    if pending.submitted_revision == Some(revision) {
                        pending.submitted_revision = Some(input_revision);
                    }
                }
            }
        }
        Ok(())
    }

    pub(in crate::controller) fn send_agent_keys(
        &mut self,
        host: &mut impl AgentHost,
        pane: PaneId,
        client: Reply,
        status: AgentStatus,
        keys: Vec<KeyWithModifier>,
    ) {
        let verified = match self.verify_agent_input(host, pane, &status) {
            Ok(state) => state,
            Err((outcome, message)) => {
                self.reject_control(host, &client, pane, None, outcome, message);
                return;
            },
        };
        if keys.is_empty() || keys.len() > 1024 {
            self.reject_control(
                host,
                &client,
                pane,
                None,
                AgentOutcome::Rejected,
                "send between 1 and 1024 keys",
            );
            return;
        }
        let result = self.write_verified_input(host, pane, &status, verified, |host| {
            keys.into_iter()
                .try_for_each(|key| host.write_key(pane, key, None))
        });
        match result {
            Ok(()) => self.agent_reply(
                host,
                &client,
                self.agent_result(host, pane, AgentOutcome::Ok, None),
            ),
            Err(error) => {
                self.reject_control(
                    host,
                    &client,
                    pane,
                    None,
                    AgentOutcome::Failed,
                    &error.to_string(),
                );
            },
        }
    }

    pub(in crate::controller) fn submit_prompt(
        &mut self,
        host: &mut impl AgentHost,
        pane: PaneId,
        status: AgentStatus,
        input: Option<&yinz_types::agent::provider::AgentInput>,
        request: PromptRequest,
    ) {
        let PromptRequest {
            client,
            now,
            web_command,
            preserve_draft,
            prompt,
            wait,
            timeout_ms,
            submission_id,
            released,
            accept_steered,
        } = request;
        let submission_id = submission_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        if let Err(message) = validate_submission_id(&submission_id) {
            self.reject_control(host, &client, pane, None, AgentOutcome::Rejected, message);
            return;
        }
        let origin = PromptOrigin {
            client: client.clone(),
            submission_id: submission_id.clone(),
            released: released.clone(),
        };
        if released.is_none() {
            if self.take_over_parked(host, pane, &client, &submission_id, &prompt) {
                return;
            }
            if let Some(receipt) = self.submission(pane, &submission_id) {
                if accept_steered && receipt.steered && receipt.acknowledged {
                    // Taken up since the lost reply: a refusal would invite sending it again.
                    let mut response = self.agent_result(host, pane, AgentOutcome::Submitted, None);
                    response.acknowledged = true;
                    response.turn_id.clone_from(&receipt.turn_id);
                    response.submission_id = Some(submission_id);
                    response.prompt_delivery = Some(PromptDelivery::Started);
                    self.agent_reply(host, &client, response);
                    return;
                }
                if accept_steered
                    && receipt.steered
                    && !receipt.acknowledged
                    && receipt
                        .result
                        .as_ref()
                        .is_none_or(|result| result.outcome == AgentOutcome::Steered)
                {
                    let message = receipt
                        .result
                        .as_ref()
                        .and_then(|result| result.message.clone())
                        .unwrap_or_else(|| super::wait::STEERED_MESSAGE.into());
                    let mut response =
                        self.agent_result(host, pane, AgentOutcome::Steered, Some(message));
                    response.submission_id = Some(submission_id);
                    response.prompt_delivery = Some(PromptDelivery::Started);
                    self.agent_reply(host, &client, response);
                    return;
                }
                let mut response = self.agent_result(host, pane, AgentOutcome::Rejected,
            Some(format!("submission ID is already retained; inspect its outcome with agent wait {pane} --submission {submission_id}; no input was sent")));
                response.submission_id = Some(submission_id);
                self.agent_reply(host, &client, response);
                return;
            }
        }
        let command_input = if web_command {
            match yinz_types::agent::control::web_slash_input(&status.agent.kind, input, &prompt) {
                Ok(input) => Some(input),
                Err(message) => {
                    self.refuse_prompt(host, &origin, pane, AgentOutcome::Rejected, message, None);
                    return;
                },
            }
        } else {
            None
        };
        let observation = PromptObservation::with_input(
            &status.agent.kind,
            status.agent.session_id.as_deref().unwrap_or_default(),
            &prompt,
            input,
        );
        // Match the reset check below, which sees Claude's normalized text: a reset spelled
        // with format controls must not be held either.
        let conversation_reset = !web_command
            && yinz_types::agent::control::is_conversation_reset(
                &status.agent.kind,
                input,
                &Provider::for_kind(&status.agent.kind).normalize(prompt.clone()),
            );
        let declared_reset = input
            .is_some_and(|input| input.is_reset(if web_command { prompt.trim() } else { &prompt }));
        let command_resets = web_command
            && (declared_reset
                || command_input
                    .as_ref()
                    .is_some_and(|(command, _)| super::parked::resets_conversation(command)));
        let accepts = MidTurn::new(&status.agent.kind, input);
        // A plugin agent's reset needs an idle agent, whatever its other text may do: prompts
        // around a reset that joins or waits behind a turn could not be told apart.
        let resets_plugin = accepts.declared() && (conversation_reset || command_resets);
        let mid_turn = if resets_plugin {
            MidTurn::Refused
        } else {
            accepts
        };
        let admission = match self.prompt_gate(
            host,
            now,
            pane,
            &status,
            &observation,
            mid_turn,
            conversation_reset,
            timeout_ms,
            released.as_deref(),
        ) {
            PromptGate::Reject {
                outcome,
                message,
                unconfirmed,
            } => {
                self.refuse_prompt(host, &origin, pane, outcome, &message, unconfirmed);
                return;
            },
            admission => admission,
        };
        // A bootstrap can precede workspace trust. Require the live composer.
        if !self.prompt_replaces_input(host, pane, &status) {
            self.refuse_prompt(
                host,
                &origin,
                pane,
                AgentOutcome::Rejected,
                "Agent startup is incomplete; finish its setup dialogs before submitting",
                None,
            );
            return;
        }
        let adapter = Provider::for_kind(&status.agent.kind);
        let trimmed = adapter.trimmed(&prompt);
        if trimmed.is_empty()
            || prompt.len() > MAX_PROMPT_BYTES
            || prompt
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
        {
            self.refuse_prompt(
                host,
                &origin,
                pane,
                AgentOutcome::Rejected,
                "prompt must contain text, be at most 1 MiB, and contain no terminal controls",
                None,
            );
            return;
        }
        let Some(deadline) = deadline(now, timeout_ms) else {
            self.refuse_prompt(
                host,
                &origin,
                pane,
                AgentOutcome::Rejected,
                "timeout must be between 1ms and 24h",
                None,
            );
            return;
        };
        if !web_command && providers::is_command(&status.agent.kind, input, &prompt) {
            self.refuse_prompt(host, &origin, pane, AgentOutcome::Rejected, "command input requires agent send-keys; prompt accepts text, exact Claude /clear, exact Codex/Pi /new, and the exact reset command that a plugin agent declares", None);
            return;
        }
        let submit_key = match input
            .map_or("Enter", |input| input.submit_key.as_str())
            .parse()
        {
            Ok(key) => key,
            Err(_) => {
                self.refuse_prompt(
                    host,
                    &origin,
                    pane,
                    AgentOutcome::StatusUnavailable,
                    "agent provider has an invalid submit key",
                    None,
                );
                return;
            },
        };
        let submit_delay = Duration::from_millis(input.map_or_else(
            || adapter.default_submit_delay_ms(),
            |input| input.submit_delay_ms,
        ));
        if !observation.supported() {
            self.refuse_prompt(
                host,
                &origin,
                pane,
                AgentOutcome::StatusUnavailable,
                "agent provider no longer supports prompt input",
                None,
            );
            return;
        }
        let raw_prompt = prompt.clone();
        let prompt = adapter.normalize(prompt);
        if prompt.trim().is_empty() {
            self.refuse_prompt(
                host,
                &origin,
                pane,
                AgentOutcome::Rejected,
                "prompt must contain text after Claude format-character normalization",
                None,
            );
            return;
        }
        let reset = !web_command
            && yinz_types::agent::control::is_conversation_reset(
                &status.agent.kind,
                input,
                &prompt,
            );
        if (reset
            && (status.agent.state != AgentState::Idle
                || self.background_pending(pane)
                || self.parked_on(pane)
                || self
                    .agent_controls
                    .iter()
                    .any(|pending| pending.pane == pane && pending.prompt.is_some())))
            || (resets_plugin && self.turn_behind_idle(pane, now))
        {
            // Offer the unconfirmed claim only when discarding it would remove the obstacle.
            let only_unconfirmed = status.agent.state == AgentState::Idle
                && !self.background_pending(pane)
                && !self.parked_on(pane)
                && self
                    .agent_controls
                    .iter()
                    .filter(|pending| pending.pane == pane && pending.prompt.is_some())
                    .all(Pending::unconfirmed);
            let unconfirmed = only_unconfirmed
                .then(|| self.oldest_unconfirmed(pane))
                .flatten();
            self.refuse_prompt(
                host,
                &origin,
                pane,
                AgentOutcome::Rejected,
                "conversation resets require an inactive agent with no outstanding submissions",
                unconfirmed,
            );
            return;
        }
        let claude_steering = self.claude_steering(pane, &status.agent);
        let steering = claude_steering || self.can_steer(host, pane, &status.agent, mid_turn, now);
        // A held prompt's composer is checked at release: the earlier prompt's paste may
        // still occupy it now.
        if !matches!(admission, PromptGate::Park { .. })
            && claude_steering
            && preserve_draft
            && !self.claude_steering_composer(host, pane)
        {
            self.refuse_prompt(host, &origin, pane, AgentOutcome::Rejected, "preserving the draft requires a verified empty composer; retry without preserve-draft to replace it", None);
            return;
        }
        let clear_key = match input
            .map_or("Ctrl c", |input| input.clear_key.as_str())
            .parse::<KeyWithModifier>()
        {
            Ok(key) => key,
            _ => {
                self.refuse_prompt(
                    host,
                    &origin,
                    pane,
                    AgentOutcome::StatusUnavailable,
                    "agent provider has an invalid clear key",
                    None,
                );
                return;
            },
        };
        match admission {
            PromptGate::Park { blocker } => {
                let parked = ParkedPrompt {
                    client,
                    kind: status.agent.kind.clone(),
                    conversation: status.agent.session_id.clone(),
                    submission_id,
                    prompt: raw_prompt,
                    preserve_draft,
                    web_command,
                    resets_conversation: command_resets,
                    accept_steered,
                    wait,
                    deadline,
                    parked_revision: host.agent_input_revision(pane),
                    blocker,
                    input: input.cloned(),
                };
                self.park_prompt(host, pane, parked, released.is_some());
                return;
            },
            PromptGate::Admit => {
                self.supersede_unconfirmed(pane, &submission_id);
                // The plugin may have declared mid-turn input after an earlier prompt was sent.
                // That prompt still owns its turn; this one's input must not end its observation.
                if mid_turn.declared() && self.beside_turn(pane, &status.agent, now) {
                    for pending in self.agent_controls.iter_mut().filter(|pending| {
                        pending.pane == pane && pending.mid_turn == MidTurn::Refused
                    }) {
                        pending.mid_turn = mid_turn;
                    }
                }
            },
            PromptGate::Reject { .. } => return,
        }
        let after_reset = !reset && !web_command && self.follows_declared_reset(pane, &status);
        if after_reset {
            // The new input supersedes what the reset may have left in the editor.
            self.agent_clear_inputs.remove(&pane);
        }
        let protected = self.protected_submissions();
        let submissions = self.agent_submissions.entry(pane).or_default();
        // A released prompt keeps the receipt it was given when it was held.
        if !submissions
            .iter()
            .any(|submission| submission.id == submission_id)
        {
            submissions.push_back(Submission {
                prompt_delivery: None,
                id: submission_id.clone(),
                kind: status.agent.kind.clone(),
                conversation: status.agent.session_id.clone(),
                acknowledged: false,
                turn_id: None,
                result: None,
                steered: false,
            });
        }
        prune_submissions(submissions, protected.get(&pane));
        // Claim and observe before input; hooks cannot overtake this screen instruction.
        let pending = Pending {
            client: Some(client.clone()),
            pane,
            kind: status.agent.kind.clone(),
            conversation: status.agent.session_id.clone(),
            deadline: Some(deadline),
            input_revision: host.agent_input_revision(pane),
            prompt: (!web_command).then_some(observation),
            command: web_command,
            command_enter_sent: false,
            submission_id: Some(submission_id),
            clear: reset,
            steering,
            wait,
            until: AgentState::Idle,
            session_ended: false,
            abandoned: false,
            blocks_steering: false,
            resolved: false,
            delivery: None,
            enter_at: None,
            submit_key,
            submit_delay,
            last_write_at: None,
            superseded: false,
            abandon: None,
            accept_steered,
            queued: false,
            submit_receipt: false,
            waiting_report: (status.agent.state == AgentState::Waiting)
                .then(|| self.agent_lifecycle.get(&pane).map(|l| l.last_report))
                .flatten(),
            command_resets,
            declared_reset,
            settle_at: None,
            after_reset,
            mid_turn,
            beside_turn: None,
            submitted_revision: None,
        };
        // Expose Claude's slash command before its arguments can collapse into a chip,
        // and type Codex's `/new`: a pasted command is draft text, not a command.
        // Keep whitespace in the paste: typing a newline or tab would send a key.
        let (prefix, paste) = command_input
            .unwrap_or_else(|| providers::encode_prompt(&status.agent.kind, input, prompt));
        // Clearing an empty editor can interrupt the running turn, so an editor that is
        // already empty is left alone, and so is one that cannot be read or safely cleared.
        // Claude's clearing bytes only edit text, so they need no visible editor.
        // A plugin agent's editor cannot be read, so only the record of consumed input counts.
        let keep_editor = if mid_turn.declared() {
            self.beside_turn(pane, &status.agent, now)
                && self.input_consumed(host, pane, &status.agent)
        } else {
            steering
                && ((claude_steering && preserve_draft)
                    || adapter == Provider::Agy
                    || (matches!(
                        crate::providers::busy_clear(&status.agent.kind),
                        crate::providers::BusyClear::ClearKey
                    ) && !crate::providers::visible_composer(host, pane, &status.agent.kind))
                    || crate::providers::empty_composer(host, pane, &status.agent.kind))
        };
        if keep_editor {
            self.deliver_agent_prompt(host, pending, prefix, paste);
            return;
        }
        self.begin_draft_clear(
            host,
            pane,
            status.agent,
            client,
            now,
            deadline,
            Some((pending, prefix, paste, clear_key)),
        );
    }
}
