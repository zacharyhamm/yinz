use super::*;

/// How long after a wait was reported its dialog may still be missing from the screen.
const DIALOG_DRAW_TIME: Duration = Duration::from_secs(1);

impl super::AgentController {
    pub fn agent_status(
        &self,
        host: &impl AgentHost,
        pane_id: PaneId,
        pending_claim: Option<NotReadyReason>,
    ) -> Option<AgentStatus> {
        let info = host.pane_info(pane_id)?;
        let mut agent = info.process.agent?;
        self.aggregate_claude_state(pane_id, &mut agent);
        let readiness = self.agent_readiness(
            host,
            pane_id,
            &agent,
            info.process.is_held,
            info.process.exited,
        )?;
        let status_available = readiness.status_available();
        let prompt_supported = readiness.prompt_supported();
        let cwd = agent.cwd.clone().or_else(|| host.terminal_cwd(pane_id));
        let mid_turn = MidTurn::registered(&agent.kind);
        let works_in_editor = agent.state == AgentState::Busy && mid_turn.accepted();
        // An accepted turn has its own identity. While the agent works, its unknown outcome
        // does not keep anyone from steering; once idle, it still needs attention.
        let claims_editor =
            |reason: &NotReadyReason| !works_in_editor || *reason != NotReadyReason::UnresolvedTurn;
        let not_ready_reason = if self.agent_draft_clears.contains_key(&pane_id) {
            Some(NotReadyReason::ClearingDraft)
        } else if !prompt_supported {
            Some(NotReadyReason::PromptUnsupported)
        } else if agent.state != AgentState::Idle && !works_in_editor {
            Some(NotReadyReason::NotIdle)
        } else if let Some(reason) = pending_claim.filter(claims_editor).or_else(|| {
            self.agent_controls
                .iter()
                .filter(|pending| pending.pane == pane_id)
                .filter_map(Pending::not_ready_reason)
                .find(claims_editor)
        }) {
            Some(reason)
        } else if self.claude_steering(pane_id, &agent) {
            (!self.claude_steering_composer(host, pane_id))
                .then_some(NotReadyReason::UnconsumedInput)
        } else if mid_turn.declared()
            && (agent.state == AgentState::Busy
                || self
                    .agent_controls
                    .iter()
                    .any(|pending| pending.pane == pane_id && pending.awaits_take_up()))
            && self.input_consumed(host, pane_id, &agent)
        {
            None
        } else if (readiness.provisional_lifecycle
            && !providers::startup_composer(host, pane_id, &agent.kind, true))
            || !(self.agent_lifecycle.get(&pane_id).is_some_and(|lifecycle| {
                lifecycle.input_revision == Some(host.agent_input_revision(pane_id))
            }) || (readiness.provisional_lifecycle
                && self.agent_dialog_inputs.get(&pane_id).is_some_and(|input| {
                    input.startup
                        && input.kind == agent.kind
                        && input.conversation.is_none()
                        && input.input_revision == host.agent_input_revision(pane_id)
                        && host.agent_input_at(pane_id).is_some_and(|at| {
                            host.last_output(pane_id).is_some_and(|output| output > at)
                        })
                })))
        {
            Some(NotReadyReason::UnconsumedInput)
        } else {
            None
        };
        let not_ready_reason = not_ready_reason.filter(|reason| {
            *reason != NotReadyReason::UnconsumedInput
                // Being able to clear a Claude draft does not mean it has been
                // consumed. Finishing the last worker must not make that draft ready.
                || providers::draft_composer(host, pane_id, &agent.kind)
                    .is_none_or(|composer| agent.kind == "claude" && !composer.empty)
                || self.claude_steering(pane_id, &agent)
                || self.background_pending(pane_id)
        });
        let lifecycle = self.agent_lifecycle.get(&pane_id).filter(|lifecycle| {
            lifecycle.kind == agent.kind
                && agent.session_id.as_ref() == Some(&lifecycle.conversation)
        });
        Some(AgentStatus {
            pane_id,
            session: host.session_name().to_owned(),
            host_id: host
                .host_id()
                .context("agent status needs the host id")
                .to_log()
                .ok()?,
            tab_id: host.tab_for_pane(pane_id),
            is_suppressed: info.focus.is_suppressed,
            program_status: info.process.program_status.clone(),
            target: info.process.target,
            cwd,
            branch: self
                .agent_launches
                .get(&pane_id)
                .and_then(|launch| launch.branch.clone()),
            ready: not_ready_reason.is_none(),
            not_ready_reason,
            status_available,
            prompt_supported,
            readiness: Some(readiness),
            input_revision: Some(host.agent_input_revision(pane_id)),
            clear_draft_supported: prompt_supported
                && (providers::draft_composer(host, pane_id, &agent.kind).is_some()
                    || (composer::plugin_clear_key(&agent.kind).is_some()
                        && self.composer_reported(pane_id, &agent))),
            background: lifecycle.is_some_and(Lifecycle::event_background),
            background_tasks: lifecycle
                .map(Lifecycle::background_tasks)
                .unwrap_or_default(),
            agent,
        })
    }

    fn agent_readiness(
        &self,
        host: &impl AgentHost,
        pane_id: PaneId,
        agent: &AgentInfo,
        held: bool,
        exited: bool,
    ) -> Option<AgentReadiness> {
        let input = host.pane_input(pane_id)?;
        let lifecycle = self.agent_lifecycle.get(&pane_id);
        let process_matches = input.matches_agent(&agent.kind);
        Some(AgentReadiness {
            kind_supported: supports_prompt(&agent.kind),
            reported: agent.source == AgentSource::Reported,
            lifecycle_kind: lifecycle.map(|lifecycle| lifecycle.kind.clone()),
            lifecycle_session_id: lifecycle.map(|lifecycle| lifecycle.conversation.clone()),
            lifecycle_matches: agent.session_id.as_ref().is_some_and(|conversation| {
                self.has_agent_lifecycle(pane_id, &agent.kind, conversation)
            }),
            provisional_lifecycle: self.provisional(pane_id, agent),
            last_report_age_ms: lifecycle.map(|lifecycle| {
                u64::try_from(lifecycle.last_report.elapsed().as_millis()).unwrap_or(u64::MAX)
            }),
            held,
            exited,
            agent_exited: agent.state == AgentState::Exited,
            suspended: input.suspended,
            sync_active: input.sync_active,
            excluded_from_sync: input.excluded_from_sync,
            command_present: input.command_present,
            command_kind: input.command_kind,
            process_matches,
            bracketed_paste: input.bracketed_paste,
        })
    }

    pub(in crate::controller) fn detected_agent_status(
        &self,
        host: &impl AgentHost,
        pane_id: PaneId,
    ) -> Option<AgentStatus> {
        let PaneId::Terminal(id) = pane_id else {
            return None;
        };
        let info = host.pane_info(pane_id)?;
        if info.process.agent.is_some() || info.process.is_held || info.process.exited {
            return None;
        }
        let (program, args) = host.foreground_command(id)?.split_first()?;
        let kind =
            yinz_types::agent::kind_from_program_and_args(std::path::Path::new(program), args)?;
        let cwd = host.terminal_cwd(pane_id);
        let agent = AgentInfo {
            kind: kind.to_owned(),
            state: AgentState::Busy,
            source: AgentSource::Detected,
            detail: None,
            waiting_on: None,
            wait_reason: None,
            wait_needs_a_person: false,
            cwd: cwd.clone(),
            session_id: None,
            run_id: None,
        };
        Some(AgentStatus {
            pane_id,
            session: host.session_name().to_owned(),
            host_id: host
                .host_id()
                .context("agent status needs the host id")
                .to_log()
                .ok()?,
            tab_id: host.tab_for_pane(pane_id),
            is_suppressed: info.focus.is_suppressed,
            program_status: info.process.program_status.clone(),
            target: info.process.target,
            cwd: cwd.clone(),
            branch: None,
            ready: false,
            not_ready_reason: Some(NotReadyReason::Unmanaged),
            status_available: false,
            prompt_supported: false,
            input_revision: Some(host.agent_input_revision(pane_id)),
            clear_draft_supported: false,
            background: false,
            background_tasks: Vec::new(),
            readiness: self.agent_readiness(
                host,
                pane_id,
                &agent,
                info.process.is_held,
                info.process.exited,
            ),
            agent,
        })
    }

    /// Whether text typed now reaches a prompt editor beside unfinished work. A wait counts
    /// only while its editor is visibly open and empty: a dialog replaces the editor, and one
    /// reported just now may not be drawn yet.
    pub(in crate::controller) fn can_steer(
        &self,
        host: &impl AgentHost,
        pane: PaneId,
        agent: &AgentInfo,
        mid_turn: MidTurn,
        now: Instant,
    ) -> bool {
        mid_turn.accepted()
            && match agent.state {
                AgentState::Busy => true,
                // Yinz cannot tell a plugin agent's editor from its dialog.
                AgentState::Waiting if mid_turn.declared() => false,
                AgentState::Waiting => {
                    self.agent_lifecycle.get(&pane).is_some_and(|lifecycle| {
                        now.saturating_duration_since(lifecycle.last_report) >= DIALOG_DRAW_TIME
                    }) && crate::providers::empty_composer(host, pane, &agent.kind)
                },
                _ => false,
            }
    }

    /// Whether a prompt written now lands beside a turn: one that runs, or one the agent may
    /// still start for queued text although it reports idle.
    pub(in crate::controller) fn beside_turn(
        &self,
        pane: PaneId,
        agent: &AgentInfo,
        now: Instant,
    ) -> bool {
        agent.state == AgentState::Busy || self.turn_behind_idle(pane, now)
    }

    /// Whether an agent that reports idle has, or may be about to start, a turn. The end of an
    /// older turn can be reported after the agent already took up queued text.
    pub(in crate::controller) fn turn_behind_idle(&self, pane: PaneId, now: Instant) -> bool {
        self.may_take_up_queued(pane, now)
            || self.agent_lifecycle.get(&pane).is_some_and(|lifecycle| {
                lifecycle.closeout_turn.is_some()
                    && lifecycle.closeout_turn != lifecycle.ended_turn
                    && self.agent_controls.iter().any(|pending| {
                        pending.pane == pane
                            && !pending.resolved
                            && pending.prompt.as_ref().is_some_and(|prompt| {
                                prompt.acknowledged()
                                    && prompt.turn_id() == lifecycle.closeout_turn.as_deref()
                            })
                    })
            })
    }

    /// Whether everything written to the pane is known to have left the editor. Prompts Yinz
    /// submitted and dialog answers it tracked are no draft, even before a report confirms them.
    pub(in crate::controller) fn input_consumed(
        &self,
        host: &impl AgentHost,
        pane: PaneId,
        agent: &AgentInfo,
    ) -> bool {
        let revision = host.agent_input_revision(pane);
        self.agent_lifecycle
            .get(&pane)
            .is_some_and(|lifecycle| lifecycle.input_revision == Some(revision))
            || self.agent_controls.iter().any(|pending| {
                pending.pane == pane
                    && pending.awaits_take_up()
                    && pending.emptied_editor_at() == Some(revision)
            })
            || self.agent_dialog_inputs.get(&pane).is_some_and(|input| {
                input.kind == agent.kind
                    && input.conversation == agent.session_id
                    && input.input_revision == revision
            })
    }

    pub(super) fn claude_steering_composer(&self, host: &impl AgentHost, pane: PaneId) -> bool {
        providers::draft_composer(host, pane, "claude").is_some_and(|c| c.empty)
            && self.agent_lifecycle.get(&pane).is_some_and(|lifecycle| {
                lifecycle.input_revision == Some(host.agent_input_revision(pane))
            })
    }
}
