//! Agent status, tab labels, mentions and list responses.

use super::{
    classify, status_cell, Activity, AgentPane, AgentStatus, HookFeeds, HookPhase, Summaries,
    POLL_SECONDS,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use yinz_tile::prelude::TabId;
use yinz_types::agent::AgentState;
use yinz_types::tab_bar::TabTitle;

/// Resolve display reports locally; notification feeds remain provider-only.
fn presentation_feeds(panes: &[AgentPane], hooks: &HookFeeds) -> HookFeeds {
    let mut display = hooks.clone();
    for pane in panes {
        if let Some(feed) = pane.agent.as_ref().and_then(super::HookFeed::from_agent) {
            display.insert(pane.pane_id, feed);
        }
    }
    display
}

/// How many lines of a pane the model sees for each agent in one `agent_list`.
pub(super) const PREVIEW_LINES: usize = 20;
/// The hard ceiling on one preview, whatever those lines hold.
pub(super) const PREVIEW_CHARS: usize = 500;

/// Fall back to screen activity only when the agent hasn't reported a phase.
/// A summary can flag a wait only while the same screen is still idle.
pub(crate) fn running_state(
    summaries: &Summaries,
    activity: &Activity,
    hooks: &HookFeeds,
    pane_id: u32,
) -> Option<AgentState> {
    if let Some(feed) = hooks.get(&pane_id) {
        return Some(match feed.phase {
            HookPhase::Busy => AgentState::Busy,
            HookPhase::Waiting => AgentState::Waiting,
            HookPhase::Idle => AgentState::Idle,
        });
    }
    let &(hash, polls) = activity.get(&pane_id)?;
    Some(if polls == 0 {
        AgentState::Busy
    } else if summaries
        .get(&pane_id)
        .is_some_and(|s| s.awaiting && s.hash == hash)
    {
        AgentState::Waiting
    } else {
        AgentState::Idle
    })
}

pub(super) fn awaiting_confirmation(
    summaries: &Summaries,
    activity: &Activity,
    hooks: &HookFeeds,
    status: AgentStatus,
    pane_id: u32,
) -> bool {
    status == AgentStatus::Running
        && running_state(summaries, activity, hooks, pane_id) == Some(AgentState::Waiting)
}

/// Marks reported state in agent details and notifications.
/// Compact list rows omit this marker.
pub const HOOK_MARKER: &str = "◆";

/// Full provider name, with its reported-state marker and optional remote host.
pub fn kind_cell(kind: &str, host: Option<&str>, hooked: bool) -> String {
    let mut cell = kind.to_owned();
    if hooked {
        cell.push_str(HOOK_MARKER);
    }
    if let Some(host) = host {
        cell.push('@');
        cell.push_str(host);
    }
    cell
}

/// The project each tab agrees on.
///
/// One entry for each tab whose agents all name the same project. An agent with
/// no known project is ignored, not a veto. A tab with no agent, and a global
/// pane, which is in no tab, get no entry.
pub fn tab_projects(
    panes: &[AgentPane],
    manual: &BTreeMap<u32, String>,
    owners: &BTreeMap<u32, String>,
) -> BTreeMap<TabId, String> {
    // `None` is a tab that two projects disagree over. It stays in the map, so a
    // later agent of one project cannot make the tab agree again.
    let mut found: BTreeMap<TabId, Option<String>> = BTreeMap::new();
    for pane in panes {
        if classify(pane, manual).is_none() {
            continue;
        }
        let (Some((tab_id, _)), Some(owner)) = (&pane.tab, owners.get(&pane.pane_id)) else {
            continue;
        };
        found
            .entry(*tab_id)
            .and_modify(|agreed| {
                if agreed.as_deref() != Some(owner.as_str()) {
                    *agreed = None;
                }
            })
            .or_insert_with(|| Some(owner.clone()));
    }
    found
        .into_iter()
        .filter_map(|(tab_id, agreed)| Some((tab_id, agreed?)))
        .collect()
}

/// Every project/branch pair a tab's panes are working on, sorted without repeats.
///
/// The other half of [`tab_projects`], and it differs from that one twice over.
/// That one asks which project *owns* a tab and refuses to answer for a tab two
/// projects share, because an assignment has to name one project. Naming the tab
/// does not — a tab with a pane in each of two checkouts is honestly described
/// by both, and saying so is more use than falling back to "Tab #4".
///
/// And it counts *every* pane, where `tab_projects` counts agents. Ownership is
/// about which project's work a tab is doing, and only an agent does work. A
/// name is about where the tab is, and a shell sitting in a checkout answers
/// that as well as an agent does — better, in the ordinary session that has no
/// agents in it at all. That is why no `manual` overrides are needed here: they
/// exist to say which panes are agents, and this no longer asks.
///
/// Sorted so the label does not shuffle when the panes come back in another
/// order. A tab whose panes have no known project gets no entry, as before.
pub fn tab_project_labels<'a>(
    panes: impl IntoIterator<Item = &'a AgentPane>,
    owners: &BTreeMap<u32, (String, Option<String>)>,
) -> BTreeMap<TabId, Vec<(String, Option<String>)>> {
    let mut found: BTreeMap<TabId, BTreeSet<(String, Option<String>)>> = BTreeMap::new();
    for pane in panes {
        let (Some((tab_id, _)), Some(owner)) = (&pane.tab, owners.get(&pane.pane_id)) else {
            continue;
        };
        found.entry(*tab_id).or_default().insert(owner.clone());
    }
    found
        .into_iter()
        .map(|(tab_id, projects)| (tab_id, projects.into_iter().collect()))
        .collect()
}

/// Name every one of these sorted, unique project/branch pairs, without repeating a project that
/// the entry before it has. The bars shorten the label to the room they have.
pub fn tab_project_label(projects: &[(String, Option<String>)]) -> Option<String> {
    let names: Vec<_> = projects
        .iter()
        .enumerate()
        .map(|(index, (project, branch))| match branch {
            Some(branch) if index > 0 && projects[index - 1].0 == *project => branch.clone(),
            Some(branch) => format!("{project}:{branch}"),
            None => project.clone(),
        })
        .collect();
    (!names.is_empty()).then(|| TabTitle::label(&names))
}

/// The `@`-mention bodies in a message: the maximal leading run of kind characters
/// after each `@`, lowercased. `@codex,` mentions codex — punctuation ends a
/// mention rather than voiding it. `a@b` and a bare `@` mention nothing.
fn mentions(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter_map(|token| token.strip_prefix('@'))
        .map(|body| {
            body.chars()
                .map(|c| c.to_ascii_lowercase())
                .take_while(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '-'
                })
                .collect::<String>()
        })
        .filter(|body| !body.is_empty())
        .collect()
}

/// The context block a message's `@`-mentions earn, or `None` when none resolve.
///
/// One line per resolved agent, e.g. `[@codex is agent pane 3 (codex, busy) on tab
/// "work"]`. An all-digit mention names a pane id, anything else a kind — which may
/// match several agents, and earns a line for each. A mention that resolves to
/// nothing says nothing: the model has `agent_list` for what the snapshot does not
/// know.
pub fn mention_context(
    text: &str,
    panes: &[AgentPane],
    manual: &BTreeMap<u32, String>,
    activity: &Activity,
    hooks: &HookFeeds,
) -> Option<String> {
    let display_feeds = presentation_feeds(panes, hooks);
    let hooks = &display_feeds;
    // (mention as typed, pane id), deduped by pane, first-appearance order.
    let mut found: Vec<(String, u32)> = Vec::new();
    let mut claim = |body: &str, pane_id: u32| {
        if !found.iter().any(|(_, id)| *id == pane_id) {
            found.push((body.to_owned(), pane_id));
        }
    };
    for body in mentions(text) {
        if let Ok(id) = body.parse::<u32>() {
            if panes
                .iter()
                .any(|pane| pane.pane_id == id && classify(pane, manual).is_some())
            {
                claim(&body, id);
            }
        } else {
            for pane in panes {
                if classify(pane, manual).is_some_and(|(kind, _)| kind == body) {
                    claim(&body, pane.pane_id);
                }
            }
        }
    }

    let lines: Vec<String> = found
        .iter()
        .filter_map(|(body, id)| {
            let pane = panes.iter().find(|pane| pane.pane_id == *id)?;
            let (kind, _) = classify(pane, manual)?;
            let mut line = format!(
                "[@{body} is agent pane {id} ({kind}, {})",
                status_cell(pane.status, activity.get(id), hooks.get(id))
            );
            if let Some((_, name)) = &pane.tab {
                line.push_str(&format!(" on tab \"{name}\""));
            }
            line.push(']');
            Some(line)
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// What Tab may complete after `@`: each agent kind once, then each agent's pane id.
pub fn mention_candidates(panes: &[AgentPane], manual: &BTreeMap<u32, String>) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    for pane in panes {
        if let Some((kind, _)) = classify(pane, manual)
            && !candidates.iter().any(|candidate| candidate == &kind)
        {
            candidates.push(kind.to_owned());
        }
    }
    for pane in panes {
        if classify(pane, manual).is_some() {
            candidates.push(pane.pane_id.to_string());
        }
    }
    candidates
}

/// The tail of what a pane is showing.
///
/// Trailing blank lines go first: a viewport read is mostly empty below the prompt, and
/// twenty lines of nothing would tell the model nothing. Control characters are dropped
/// rather than escaped — they are cursor moves it cannot act on, and every one of them
/// is paid for on every subsequent turn.
pub fn preview(text: &str) -> String {
    tail(text, PREVIEW_LINES, PREVIEW_CHARS)
}

/// The last `lines` lines of `text`, capped at `chars`.
///
/// The body of [`preview`], taken apart when the idle summary wanted a bigger cut of the
/// same pane under the same rules — one place that knows a viewport read is mostly empty
/// below the prompt, and that a control character is a cursor move nobody downstream can
/// act on.
pub fn tail(text: &str, lines: usize, chars: usize) -> String {
    let mut kept: Vec<&str> = text.lines().collect();
    while kept.last().is_some_and(|line| line.trim().is_empty()) {
        kept.pop();
    }
    kept[kept.len().saturating_sub(lines)..]
        .join("\n")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .take(chars)
        .collect()
}

/// Every agent among `panes`, as the compact JSON array `agent_list` answers with.
///
/// `read` is injected rather than called: reading a pane is a host call, and this
/// module has to stay testable on the host triple. It runs one time for each agent,
/// and not at all for a pane that is not one.
pub fn list_json(
    panes: &[AgentPane],
    manual: &BTreeMap<u32, String>,
    activity: &Activity,
    owners: &BTreeMap<u32, String>,
    branches: &BTreeMap<u32, String>,
    summaries: &Summaries,
    hooks: &HookFeeds,
    mut read: impl FnMut(u32) -> String,
) -> String {
    let display_feeds = presentation_feeds(panes, hooks);
    let hooks = &display_feeds;
    let items: Vec<Value> = panes
        .iter()
        .filter_map(|pane| {
            let (kind, source) = classify(pane, manual)?;
            let mut item = json!({
                "pane_id": pane.pane_id,
                "kind": kind,
                "source": source,
                "status": pane.status.as_str(),
                "title": pane.title,
                "preview": preview(&read(pane.pane_id)),
            });
            // The exact number the picker rounds to minutes. Only for a running
            // agent the poll has observed; absent means "no idea yet".
            if pane.status == AgentStatus::Running
                && let Some((_, polls)) = activity.get(&pane.pane_id)
            {
                item["idle_seconds"] = json!(u64::from(*polls) * POLL_SECONDS);
            }
            if let Some((tab_id, name)) = &pane.tab {
                item["tab_id"] = json!(tab_id);
                item["tab"] = json!(name);
            }
            // The folder and the project the poll found for it. Absent means the
            // host did not report a folder for this pane.
            if let Some(cwd) = &pane.cwd {
                item["cwd"] = json!(cwd);
            }
            if let Some(host) = &pane.host {
                item["host"] = json!(host);
            }
            if let Some(owner) = owners.get(&pane.pane_id) {
                item["project"] = json!(owner);
            }
            // The branch of the checkout the agent sits in, which the picker
            // groups by. Absent on a folder Git does not claim and on a
            // detached HEAD.
            if let Some(branch) = branches.get(&pane.pane_id) {
                item["branch"] = json!(branch);
            }
            let summary = summaries.get(&pane.pane_id);
            if let Some(summary) = summary {
                item["summary"] = json!(summary.text);
            }
            // Omit the flag until we have evidence about the pane.
            let feed = hooks.get(&pane.pane_id);
            if feed.is_some() || summary.is_some() {
                item["awaiting_confirmation"] = json!(awaiting_confirmation(
                    summaries,
                    activity,
                    hooks,
                    pane.status,
                    pane.pane_id
                ));
            }
            if let Some(feed) = feed {
                item["hooks"] = json!(true);
                if let Some(waiting_on) = &feed.waiting_on {
                    item["waiting_on"] = json!(waiting_on);
                }
                item["state"] = json!(status_cell(
                    pane.status,
                    activity.get(&pane.pane_id),
                    Some(feed)
                ));
            }
            Some(item)
        })
        .collect();
    Value::Array(items).to_string()
}
