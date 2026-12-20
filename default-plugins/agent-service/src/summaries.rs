use crate::observe::{activity_window, pane_text};
use crate::{Effects, Host, PaneChange, State};
use agent_proto::{
    agents::{self, AgentPane, AgentRun, AgentStatus, HookPhase, RunEntryKind, Summary},
    envelope,
    llm::{self, Endpoint},
    projects::Probed,
};
use std::collections::{BTreeMap, BTreeSet};
use yinz_plugin_protocol::TypedReply;
use yinz_tile::prelude::*;

const MAX_TICKS: u32 = 12;
const MAX_PROMPT_CHARS: usize = 600;
const SUMMARY_PANE: &str = "summary_pane";
const SUMMARY_RUN: &str = "summary_run";
const SUMMARY_ID: &str = "summary_id";

/// What a summary is made from, besides the run itself.
#[derive(Clone, Copy)]
pub struct SummaryInput<'a> {
    pub state: &'a State,
    pub repositories: &'a Probed,
    /// The service's alias configuration.
    pub config: &'a BTreeMap<String, String>,
    /// The session environment.
    pub env: &'a BTreeMap<String, String>,
    pub now_ms: i64,
}

/// Whose run snapshot [`Summaries::finish`] needs.
#[derive(Debug, PartialEq, Eq)]
pub enum SummaryTarget {
    Pane(TerminalId),
    Run(String),
}

struct Accepted {
    /// `None` until the pane reports its first conversation.
    conversation: Option<String>,
    summary: Summary,
}

struct PaneRequest {
    id: u64,
    ticks: u32,
    /// The screen this request described, or 0 for a run.
    hash: u64,
    conversation: Option<String>,
    run: Option<String>,
}

struct RunRequest {
    id: u64,
    ticks: u32,
}

/// Summaries of agent panes and archived runs.
///
/// Run snapshots come from the caller and are changed in place, and only when a summary is
/// accepted. The caller persists a changed run under the storage revision it read with it.
///
/// A pane is known while the normal list shows it and it is classified as an agent. A hidden
/// pane, unless a stack lists it, loses its kept prompt, accepted summary and pending request at
/// the next [`Summaries::tick`]. Hiding and showing it between two ticks loses nothing.
pub struct Summaries {
    accepted: BTreeMap<u32, Accepted>,
    /// What the user last asked in each pane, with the conversation they asked it in.
    prompts: BTreeMap<u32, (String, String)>,
    pane_requests: BTreeMap<u32, PaneRequest>,
    run_requests: BTreeMap<String, RunRequest>,
    last_id: u64,
    window: u64,
}

impl Default for Summaries {
    fn default() -> Self {
        Self {
            accepted: BTreeMap::new(),
            prompts: BTreeMap::new(),
            pane_requests: BTreeMap::new(),
            run_requests: BTreeMap::new(),
            last_id: 0,
            window: activity_window(ElapsedMillis::new(0)),
        }
    }
}

impl Summaries {
    pub(crate) fn cancel_requests(&mut self) {
        self.pane_requests.clear();
        self.run_requests.clear();
    }

    /// The accepted pane summaries, for [`crate::Enrichment`].
    pub fn by_pane(&self) -> agents::Summaries {
        self.accepted
            .iter()
            .map(|(id, accepted)| (*id, accepted.summary.clone()))
            .collect()
    }

    /// Take the effects of every state call, in order.
    pub fn apply(&mut self, state: &State, effects: &Effects) {
        for (pane, change) in &effects.panes {
            let id = pane.get();
            match change {
                PaneChange::Closed
                | PaneChange::Replaced
                | PaneChange::Exited
                | PaneChange::CommandReleased => {
                    self.prompts.remove(&id);
                    self.accepted.remove(&id);
                    self.pane_requests.remove(&id);
                },
                PaneChange::Prompt {
                    conversation,
                    submitted,
                } => match submitted.as_deref().map(kept_prompt) {
                    // The kept prompt follows the pane the user sees, so a submission in a
                    // hidden one changes nothing.
                    Some(Some(_)) if state.visible_agent(id).is_none() => {},
                    Some(Some(prompt)) => {
                        self.prompts.insert(id, (conversation.clone(), prompt));
                    },
                    // A conversation that ended or a submission without text. Whichever
                    // conversation it names, the pane has no current question.
                    _ => {
                        self.prompts.remove(&id);
                    },
                },
                PaneChange::Location { .. } => {},
            }
        }
        self.reconcile(state);
    }

    /// Drop what belongs to a pane that is gone or that now runs another conversation.
    ///
    /// A missing feed is not another conversation: the pane report that ends one arrives before
    /// its SessionEnd, and [`PaneChange::Prompt`] is what forgets the prompt then.
    fn reconcile(&mut self, state: &State) {
        if state.is_settling() {
            return;
        }
        let live: BTreeSet<_> = state.all_panes().map(|pane| pane.pane_id).collect();
        let feed = |id: &u32| {
            let feed = state.snapshot().hooks.get(id)?;
            Some(feed.session_id.as_str())
        };
        // Something made before the pane reported a conversation belongs to the first one.
        let continues = |id: &u32, conversation: &mut Option<String>| {
            live.contains(id)
                && feed(id).is_none_or(|current| {
                    conversation.get_or_insert_with(|| current.to_owned()) == current
                })
        };
        self.prompts.retain(|id, (conversation, _)| {
            live.contains(id) && feed(id).is_none_or(|current| conversation == current)
        });
        self.accepted
            .retain(|id, accepted| continues(id, &mut accepted.conversation));
        self.pane_requests
            .retain(|id, request| continues(id, &mut request.conversation));
    }

    /// Age requests by one timer interval, and forget panes that stopped being known agents.
    pub fn tick(&mut self, state: &State, elapsed: ElapsedMillis) {
        self.window = activity_window(elapsed);
        self.pane_requests.retain(|_, request| {
            request.ticks += 1;
            request.ticks <= MAX_TICKS
        });
        self.run_requests.retain(|_, request| {
            request.ticks += 1;
            request.ticks <= MAX_TICKS
        });
        self.reconcile(state);
        if state.is_settling() {
            return;
        }
        let known = |id: &u32| state.visible_agent(*id).is_some();
        self.prompts.retain(|id, _| known(id));
        self.accepted.retain(|id, _| known(id));
        self.pane_requests.retain(|id, _| {
            state
                .visible_agent(*id)
                .is_some_and(|(pane, _)| pane.status == AgentStatus::Running)
        });
    }

    /// Describe an agent that is still in its pane. `run` is the pane's current run, if any.
    pub fn summarize_pane(
        &mut self,
        input: SummaryInput<'_>,
        host: &mut impl Host,
        pane: TerminalId,
        run: Option<&mut AgentRun>,
    ) -> Vec<PluginCommand> {
        let state = input.state;
        self.reconcile(state);
        let id = pane.get();
        let Some((pane, kind)) = state.visible_agent(id) else {
            return Vec::new();
        };
        if !llm::summaries_enabled(input.config)
            || self.pane_requests.contains_key(&id)
            || state.pending_release.contains(&id)
        {
            return Vec::new();
        }
        let endpoint = Endpoint::resolve(input.config, input.env);
        let baseline = agents::activity_hash(&state.snapshot().activity, id);
        let feed = state.snapshot().hooks.get(&id);
        let branch = branch(input.repositories, pane);
        let (body, hash) = match (feed, &endpoint) {
            (Some(feed), None) => {
                let summary = run
                    .as_deref()
                    .and_then(latest_message)
                    .and_then(|message| agents::local_summary(message, baseline.unwrap_or(0)));
                return summary.map_or_else(Vec::new, |summary| {
                    let summary = Accepted {
                        conversation: Some(feed.session_id.clone()),
                        summary,
                    };
                    self.accept(state, pane, summary, run, true, input.now_ms)
                });
            },
            (Some(feed), Some(endpoint)) => {
                let Some(history) = run.as_deref().and_then(run_history) else {
                    return Vec::new();
                };
                let asked = self
                    .prompts
                    .get(&id)
                    .filter(|(conversation, _)| *conversation == feed.session_id)
                    .map(|(_, prompt)| prompt.as_str());
                let body = agents::run_summary_request_body(
                    &endpoint.model,
                    &kind,
                    pane.cwd.as_deref(),
                    branch,
                    asked,
                    &history,
                );
                (body, 0)
            },
            (None, Some(endpoint)) => {
                let Some(baseline) = baseline else {
                    return Vec::new();
                };
                let Some(text) = self.screen(host, id, baseline) else {
                    return Vec::new();
                };
                let body = agents::summary_request_body(
                    &endpoint.model,
                    &kind,
                    pane.cwd.as_deref(),
                    branch,
                    &tail(&text),
                );
                (body, baseline)
            },
            (None, None) => return Vec::new(),
        };
        let Some(endpoint) = endpoint else {
            return Vec::new();
        };
        self.last_id += 1;
        self.pane_requests.insert(
            id,
            PaneRequest {
                id: self.last_id,
                ticks: 0,
                hash,
                conversation: feed.map(|feed| feed.session_id.clone()),
                run: run.map(|run| run.id.clone()),
            },
        );
        vec![self.request(&endpoint, body, SUMMARY_PANE, id.to_string())]
    }

    /// The text of a pane that still shows what its activity baseline was taken from, or that
    /// changed because its process wrote something.
    fn screen(&self, host: &mut impl Host, id: u32, baseline: u64) -> Option<String> {
        let reply = host.command(PluginCommand::GetPaneScrollback {
            pane_id: PaneId::Terminal(TerminalId::new(id)),
            get_full_scrollback: false,
        });
        let Ok(TypedReply::Scrollback(Some(reading))) = reply else {
            return None;
        };
        let text = pane_text(&reading);
        let recent = reading
            .last_output_ms_ago
            .is_some_and(|ago| ago.get() <= self.window);
        (!reading.is_scrolled
            && (recent || agents::fingerprint(&text) == baseline)
            && agents::worth_summarizing(&text))
        .then_some(text)
    }

    /// Describe an archived run. Its own newest prompt is the user's request.
    pub fn summarize_run(
        &mut self,
        input: SummaryInput<'_>,
        run: &mut AgentRun,
    ) -> Vec<PluginCommand> {
        self.reconcile(input.state);
        if !llm::summaries_enabled(input.config) || self.run_requests.contains_key(&run.id) {
            return Vec::new();
        }
        let Some(endpoint) = Endpoint::resolve(input.config, input.env) else {
            if let Some(summary) =
                latest_message(run).and_then(|message| agents::local_summary(message, 0))
            {
                attach_archived(run, summary, input.now_ms);
            }
            return Vec::new();
        };
        let Some(history) = run_history(run) else {
            return Vec::new();
        };
        let asked = run
            .entries
            .iter()
            .rfind(|entry| entry.kind == RunEntryKind::Prompt)
            .and_then(|entry| kept_prompt(&entry.text));
        let body = agents::run_summary_request_body(
            &endpoint.model,
            &run.kind,
            run.cwd.as_deref(),
            None,
            asked.as_deref(),
            &history,
        );
        self.last_id += 1;
        self.run_requests.insert(
            run.id.clone(),
            RunRequest {
                id: self.last_id,
                ticks: 0,
            },
        );
        vec![self.request(&endpoint, body, SUMMARY_RUN, run.id.clone())]
    }

    fn request(
        &self,
        endpoint: &Endpoint,
        body: Vec<u8>,
        key: &str,
        target: String,
    ) -> PluginCommand {
        PluginCommand::WebRequest(
            endpoint.url.clone(),
            HttpVerb::Post,
            endpoint.headers(),
            body,
            BTreeMap::from([
                (key.to_owned(), target),
                (SUMMARY_ID.to_owned(), self.last_id.to_string()),
            ]),
            None,
            None,
        )
    }

    /// What a web result answers, while its request is still pending. The caller loads that
    /// run's current snapshot for [`Summaries::finish`].
    pub fn target(&self, context: &BTreeMap<String, String>) -> Option<SummaryTarget> {
        let id: u64 = context.get(SUMMARY_ID)?.parse().ok()?;
        if let Some(run) = context.get(SUMMARY_RUN) {
            let request = self.run_requests.get(run)?;
            return (request.id == id).then(|| SummaryTarget::Run(run.clone()));
        }
        let pane: u32 = context.get(SUMMARY_PANE)?.parse().ok()?;
        let request = self.pane_requests.get(&pane)?;
        (request.id == id).then(|| SummaryTarget::Pane(TerminalId::new(pane)))
    }

    /// Accept one model reply. A reply that is late, repeated, failed or about another run
    /// changes neither the pane nor `run`.
    pub fn finish(
        &mut self,
        state: &State,
        status: u16,
        body: &[u8],
        context: &BTreeMap<String, String>,
        run: Option<&mut AgentRun>,
        now_ms: i64,
    ) -> Vec<PluginCommand> {
        // An answer for an earlier conversation must not find its request.
        self.reconcile(state);
        let succeeded = (200..300).contains(&status);
        match self.target(context) {
            Some(SummaryTarget::Run(id)) => {
                self.run_requests.remove(&id);
                if succeeded
                    && let Some(run) = run.filter(|run| run.id == id)
                    && let Some(summary) = agents::parse_summary(body, 0)
                {
                    attach_archived(run, summary, now_ms);
                }
                Vec::new()
            },
            Some(SummaryTarget::Pane(pane)) => {
                let id = pane.get();
                let Some(request) = self.pane_requests.remove(&id) else {
                    return Vec::new();
                };
                let another_run = run
                    .as_deref()
                    .is_some_and(|run| request.run.as_ref() != Some(&run.id));
                if succeeded
                    && !another_run
                    && !state.pending_release.contains(&id)
                    && let Some((pane, _)) = state.visible_agent(id)
                    && let Some(summary) = agents::parse_summary(body, request.hash)
                {
                    // The conversation can have ended since the request. Keeping its name stops
                    // the summary from passing to the next one in the pane.
                    let summary = Accepted {
                        conversation: request.conversation,
                        summary,
                    };
                    self.accept(state, pane, summary, run, false, now_ms)
                } else {
                    Vec::new()
                }
            },
            None => Vec::new(),
        }
    }

    fn accept(
        &mut self,
        state: &State,
        pane: &AgentPane,
        Accepted {
            conversation,
            mut summary,
        }: Accepted,
        run: Option<&mut AgentRun>,
        local: bool,
        now_ms: i64,
    ) -> Vec<PluginCommand> {
        let id = pane.pane_id;
        let terminal = TerminalId::new(id);
        let view = state.snapshot();
        let feed = view.hooks.get(&id);
        if let Some(feed) = feed {
            // The agent said whether it waits. The model only guesses.
            summary.awaiting = feed.phase == HookPhase::Waiting;
        }
        let previous = self.accepted.get(&id).map(|accepted| &accepted.summary);
        agents::stamp_summary(&mut summary, previous, now_ms);

        let mut commands = Vec::new();
        // A pane that is an agent by its title alone was named by somebody else.
        let owns_title =
            view.manual_kinds.contains_key(&id) || pane.agent.is_some() || pane.detected.is_some();
        if !local
            && owns_title
            && let Some(title) = agents::rename_title(&summary)
        {
            commands.push(PluginCommand::RenameTerminalPane(
                terminal,
                title.to_owned(),
            ));
        }
        if (local || !summary.awaiting) && view.focused != Some(id) {
            let kind = state
                .kind(pane)
                .map(|kind| agents::kind_cell(&kind, None, feed.is_some()));
            commands.push(PluginCommand::Notify(
                agents::summary_toast(id, kind.as_deref(), &summary),
                Some(PaneId::Terminal(terminal)),
                None,
            ));
        }
        if let Some(run) = run {
            attach(run, summary.clone(), now_ms);
        }
        self.accepted.insert(
            id,
            Accepted {
                conversation: conversation.or_else(|| feed.map(|feed| feed.session_id.clone())),
                summary,
            },
        );
        commands
    }
}

/// What a submission asked, as a summary request quotes it.
fn kept_prompt(submitted: &str) -> Option<String> {
    let question = envelope::question(submitted);
    let question = question.trim();
    (!question.is_empty()).then(|| question.chars().take(MAX_PROMPT_CHARS).collect())
}

fn branch<'a>(repositories: &'a Probed, pane: &AgentPane) -> Option<&'a str> {
    repositories
        .get(&pane.checkout_location()?)?
        .branch
        .as_deref()
}

fn tail(text: &str) -> String {
    agents::tail(text, agents::SUMMARY_LINES, agents::SUMMARY_CHARS)
}

fn latest_message(run: &AgentRun) -> Option<&str> {
    run.entries
        .iter()
        .rfind(|entry| matches!(entry.kind, RunEntryKind::Result | RunEntryKind::Message))
        .map(|entry| entry.text.as_str())
}

/// The agent's own account of a run. Earlier summaries and tool output stay out of it.
fn run_history(run: &AgentRun) -> Option<String> {
    let lines: Vec<_> = run
        .entries
        .iter()
        .filter_map(|entry| {
            let label = entry.kind.label();
            match entry.kind {
                RunEntryKind::Prompt => {
                    Some(format!("{label}: {}", envelope::question(&entry.text)))
                },
                RunEntryKind::Plan
                | RunEntryKind::Question
                | RunEntryKind::Result
                | RunEntryKind::Message => Some(format!("{label}: {}", entry.text)),
                _ => None,
            }
        })
        .collect();
    (!lines.is_empty()).then(|| tail(&lines.join("\n")))
}

fn attach_archived(run: &mut AgentRun, mut summary: Summary, now_ms: i64) {
    agents::stamp_summary(&mut summary, run.summary.as_ref(), now_ms);
    attach(run, summary, now_ms);
}

fn attach(run: &mut AgentRun, summary: Summary, now_ms: i64) {
    agents::push_summary_entry(run, &summary.text, now_ms);
    run.summary = Some(summary);
    // After the entry, so that it does not read as work nobody summarized.
    run.summarized_revision = run.revision;
}

#[cfg(test)]
#[path = "unit/summaries.rs"]
mod tests;
