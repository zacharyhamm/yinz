//! Search recorded runs without reading whole conversations on each keystroke.
use super::super::still_wanted;
use super::{row, run_action, Reader, Sessions};
use agent_proto::{
    agents::{rows, AgentRunHeader},
    launch::recorded_directory,
    run_history::{self as history, MAX_RUNS},
    store::Backend,
};
use project_data::{location::Location, projects};
use std::collections::{BTreeMap, BTreeSet};
use yinz_bus::command_palette::{
    query::AgentQuery, AgentRequest, ArchiveColumns, HistoryAction, HistoryReply, HistoryRow,
    ResumeScope,
};
use yinz_tile::prelude::*;

const MAX_HEADERS: usize = 20_000;
const MAX_HITS: usize = 4_000;

struct Hit {
    preview: Preview,
    revision: u64,
}

enum Preview {
    Entry(i64),
    Tool(String),
}

fn visible_entries() -> FetchRequest {
    FetchRequest::entity(rows::ENTRY_ENTITY).filter(agent_proto::conversation::visible_entry())
}

/// Search the indexed text, including the tool text written by agent-service.
fn entry_hits(
    request: &AgentRequest,
    backend: &Reader<'_>,
    text: &str,
    archive: bool,
    order: SortDir,
) -> Result<(BTreeMap<String, Hit>, bool), String> {
    let mut hits = BTreeMap::new();
    // Literal words, including pasted paths and punctuation, never FTS operators.
    let words = text
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(|word| format!("\"{}\"", word.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    let entries = visible_entries();
    if !words.is_empty()
        && text_hits(
            request,
            backend,
            entries.clone().search(words),
            order,
            &mut hits,
        )?
    {
        return Ok((hits, true));
    }

    // Bound the *input* to unindexed compatibility searches. LIMIT alone
    // would still walk the entire archive on every unsuccessful keystroke.
    let boundary = backend.fetch(
        &FetchRequest::entity(rows::ENTRY_ENTITY)
            .select(["id"])
            .sort_by("id", SortDir::Desc)
            .offset(MAX_HITS as u32)
            .limit(1),
    )?;
    let recent = match boundary.rows.first().and_then(|row| row.first()) {
        Some(DataValue::Int(id)) => entries.filter(Pred::gt("id", *id)),
        _ => entries,
    };
    // Only Archived agents used substring search when the first FTS page was empty.
    if archive && hits.is_empty() {
        text_hits(
            request,
            backend,
            recent.clone().filter(Pred::contains("text", text)),
            SortDir::Desc,
            &mut hits,
        )?;
    }
    let partial = tool_hits(request, backend, recent, text, &mut hits)?;
    Ok((hits, partial || !boundary.is_empty()))
}

/// Only read row identities here. A single tool result can fill a fetch by itself.
/// `order` decides which matches are left out when there are more than [`MAX_HITS`].
fn text_hits(
    request: &AgentRequest,
    backend: &Reader<'_>,
    query: FetchRequest,
    order: SortDir,
    hits: &mut BTreeMap<String, Hit>,
) -> Result<bool, String> {
    let query = query
        .select(["id", "run_id", "revision"])
        .sort_by("id", order)
        .limit(MAX_FETCH_ROWS);
    let mut offset = 0;
    loop {
        still_wanted(request)?;
        let page = backend.fetch(&query.clone().offset(offset as u32))?;
        for row in &page.rows {
            if let [DataValue::Int(id), DataValue::Text(run), DataValue::Int(rev)] = row.as_slice()
            {
                let hit = Hit {
                    preview: Preview::Entry(*id),
                    revision: *rev as u64,
                };
                // Open each run at its newest match in either order.
                if order == SortDir::Asc {
                    hits.insert(run.clone(), hit);
                } else {
                    hits.entry(run.clone()).or_insert(hit);
                }
            }
        }
        offset += page.len();
        if !page.truncated || page.is_empty() || offset >= MAX_HITS {
            return Ok(page.truncated);
        }
    }
}

/// Current captures already copy tool.text() into indexed text. Only decode
/// candidates for missing text, and match the rendered capture, never JSON keys.
fn tool_hits(
    request: &AgentRequest,
    backend: &Reader<'_>,
    entries: FetchRequest,
    text: &str,
    hits: &mut BTreeMap<String, Hit>,
) -> Result<bool, String> {
    let mut query = entries
        .filter(Pred::not_null("tool"))
        .sort_by("id", SortDir::Desc)
        .select(["id", "run_id", "revision", "kind", "tool"]);
    // ASCII words survive JSON escaping. Check the whole decoded phrase below.
    if let Some(word) = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .max_by_key(|s| s.len())
    {
        query = query.filter(Pred::contains("tool", word));
    }
    let query = query.filter(!Pred::contains("text", text));
    let mut next = query.clone();
    let mut remaining = MAX_HITS;
    loop {
        still_wanted(request)?;
        let page = backend.fetch(&next.limit(remaining as u32))?;
        for hit in history::hits_from_rows(&page, text, true) {
            hits.entry(hit.run_id).or_insert(Hit {
                preview: Preview::Tool(hit.snippet),
                revision: hit.revision,
            });
        }
        remaining -= page.len();
        if !page.truncated || remaining == 0 {
            return Ok(page.truncated);
        }
        let Some(DataValue::Int(last)) = page.rows.last().and_then(|row| row.first()) else {
            return Err("Missing tool search cursor".into());
        };
        next = query.clone().filter(Pred::lt("id", *last));
    }
}

// Discard obvious misses in SQLite before decoding JSON. Keep the final typed
// checks below: the stored JSON also contains keys, escaped text and legacy
// ownership. SQLite LIKE only folds ASCII.
fn header_candidates(
    scope: Option<&ResumeScope>,
    query: &AgentQuery,
    projects: &projects::Registry,
    hits: &BTreeMap<String, Hit>,
) -> FetchRequest {
    let mut headers = FetchRequest::entity(rows::RUN_ENTITY).select([
        "id",
        "uid",
        "header",
        "host_id",
        "yinz_session_name",
    ]);
    if let Some(ResumeScope::Directory(key)) = scope {
        let path = Location::parse(key).path;
        if let Some(name) = std::path::Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            && !name.contains(['"', '\\'])
            && !name.contains(char::is_control)
        {
            headers = headers.filter(Pred::contains("header", name));
        }
    }
    let in_json = |s: &str| {
        !s.is_empty()
            && s.is_ascii()
            && !s.contains(['"', '\\', '@', ':'])
            && !s.contains(char::is_control)
    };
    for key in ["worktree", "directory"] {
        if let Some(path) = query.filters.get(key)
            && in_json(path)
        {
            headers = headers.filter(Pred::contains("header", path));
        }
    }
    let needle = query.text.trim().to_lowercase();
    if !matches!(scope, Some(ResumeScope::Directory(_)))
        && in_json(&needle)
        && !["local", "session stopped"]
            .iter()
            .any(|field| field.contains(&needle))
        && !projects
            .values()
            .any(|project| project.name.to_lowercase().contains(&needle))
    {
        let mut pred = Pred::contains("header", &needle)
            .or(Pred::contains("host_id", &needle))
            .or(Pred::contains("yinz_session_name", &needle));
        if !hits.is_empty() {
            pred = pred.or(Pred::is_in("uid", hits.keys().cloned()));
        }
        headers = headers.filter(pred);
    }
    // A missing header cannot rule out a match. Apply the same typed checks
    // to its payload, without fetching the timelines of ordinary candidates.
    if let Some(pred) = headers.filter.take() {
        headers = headers.filter(pred.or(Pred::is_null("header")));
    }
    headers
}

fn page_headers(backend: &Reader<'_>, page: &DataRows) -> Result<Vec<AgentRunHeader>, String> {
    let missing = page
        .rows
        .iter()
        .filter_map(|row| match row.as_slice() {
            [_, DataValue::Text(uid), DataValue::Null, ..] => Some(uid.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let headers = rows::run_headers_from_rows(page);
    if missing.is_empty() {
        return Ok(headers);
    }
    let mut by_id = history::headers_by_id(backend, &missing)?;
    by_id.extend(headers.into_iter().map(|h| (h.id.clone(), h)));
    // Preserve page order across both formats, before the result limit.
    Ok(page
        .rows
        .iter()
        .filter_map(|row| match row.get(1) {
            Some(DataValue::Text(uid)) => by_id.remove(uid),
            _ => None,
        })
        .collect())
}

/// An older checkout can be absent from even thousands of global matches.
/// Within one selected directory we can search each run's revision index
/// directly, including literal fragments inside words.
fn run_hit(
    request: &AgentRequest,
    backend: &Reader<'_>,
    id: &str,
    text: &str,
) -> Result<(Option<Hit>, bool), String> {
    let entries = visible_entries().filter(Pred::eq("run_id", id));
    let mut query = entries
        .clone()
        .sort_by("revision", SortDir::Desc)
        .select(["id", "revision"])
        .limit(1);
    for word in text.split_whitespace() {
        query = query.filter(Pred::contains("text", word));
    }
    let page = backend.fetch(&query)?;
    if let Some([DataValue::Int(id), DataValue::Int(revision)]) =
        page.rows.first().map(Vec::as_slice)
    {
        return Ok((
            Some(Hit {
                preview: Preview::Entry(*id),
                revision: *revision as u64,
            }),
            false,
        ));
    }
    let mut tools = BTreeMap::new();
    let partial = tool_hits(request, backend, entries, text, &mut tools)?;
    Ok((tools.remove(id), partial))
}

fn filters_match(
    query: &AgentQuery,
    h: &AgentRunHeader,
    project: &str,
    directory: &str,
    outcome: &str,
) -> bool {
    query.filters.iter().all(|(key, value)| {
        let contains = |s: &str| s.to_lowercase().contains(&value.to_lowercase());
        match key.as_str() {
            "sort" => true,
            "since" => value
                .parse::<i64>()
                .is_ok_and(|since| h.started_at_ms >= since),
            "host" if h.host_id.is_empty() && query.filters.contains_key("session") => true,
            "host" => h.host_id.as_str().eq_ignore_ascii_case(value),
            "session" => h.yinz_session_name.as_str().eq_ignore_ascii_case(value),
            "provider" => h.kind.eq_ignore_ascii_case(value),
            "project" => project.eq_ignore_ascii_case(value),
            "run" => h.id.eq_ignore_ascii_case(value),
            "agent-session" => h.session_id.eq_ignore_ascii_case(value),
            "target" => h
                .host
                .as_deref()
                .unwrap_or("local")
                .eq_ignore_ascii_case(value),
            "outcome" => outcome.eq_ignore_ascii_case(value),
            "title" => contains(&h.title),
            "worktree" | "directory" => {
                contains(directory)
                    || h.cwd.as_deref().is_some_and(contains)
                    || h.bubblewrap.as_deref().is_some_and(contains)
            },
            _ => false,
        }
    })
}

fn record_matches(
    h: &AgentRunHeader,
    needle: &str,
    project: &str,
    directory: &str,
    outcome: &str,
) -> bool {
    let summary = h.summary.as_ref();
    [
        h.title.as_str(),
        &h.id,
        &h.session_id,
        &h.kind,
        h.host_id.as_str(),
        h.yinz_session_name.as_str(),
        project,
        directory,
        outcome,
        h.cwd.as_deref().unwrap_or_default(),
        h.bubblewrap.as_deref().unwrap_or_default(),
        h.host.as_deref().unwrap_or("local"),
        h.settings.model.as_deref().unwrap_or_default(),
        h.settings.effort.as_deref().unwrap_or_default(),
        h.previous_run_id.as_deref().unwrap_or_default(),
        h.origin_run_id.as_deref().unwrap_or_default(),
        summary.map_or("", |s| &s.title),
        summary.map_or("", |s| &s.text),
    ]
    .iter()
    .any(|field| field.to_lowercase().contains(needle))
}

struct MatchedRun {
    header: AgentRunHeader,
    hit: Option<Hit>,
    directory: String,
    outcome: String,
}

pub(super) fn search(
    request: &AgentRequest,
    backend: &Reader<'_>,
    sessions: &Sessions<'_>,
    projects: &projects::Registry,
    query: &AgentQuery,
    scope: Option<&ResumeScope>,
) -> Result<HistoryReply, String> {
    let worktrees = matches!(scope, Some(ResumeScope::Worktrees));
    let needle = query.text.trim().to_lowercase();
    let scoped = matches!(scope, Some(ResumeScope::Directory(_)));
    let sort = if scope.is_none() {
        query.archive_sort()
    } else {
        "newest"
    };
    let order = if sort == "oldest" {
        SortDir::Asc
    } else {
        SortDir::Desc
    };
    let (mut hits, mut partial) = if worktrees || scoped || needle.is_empty() {
        (BTreeMap::new(), false)
    } else {
        entry_hits(request, backend, query.text.trim(), scope.is_none(), order)?
    };
    let mut rows = Vec::new();
    let mut runs = Vec::new();
    let mut destinations = Vec::new();
    let mut seen = BTreeSet::new();
    let column: Option<fn(&MatchedRun) -> &str> = match sort {
        "title" => Some(|run| &run.header.title),
        "provider" => Some(|run| &run.header.kind),
        "model" => Some(|run| run.header.settings.model.as_deref().unwrap_or_default()),
        "session" => Some(|run| run.header.yinz_session_name.as_str()),
        "outcome" => Some(|run| &run.outcome),
        "worktree" => Some(|run| &run.directory),
        "newest" | "oldest" => None,
        _ => return Err("Unknown archive sort".into()),
    };
    let headers = header_candidates(scope, query, projects, &hits).sort_by("id", order);
    let mut next = headers.clone().limit(100);
    let mut scanned = 0;
    let mut searched_runs = 0;
    'pages: loop {
        still_wanted(request)?;
        let page = backend.fetch(&next)?;
        scanned += page.len();
        for h in page_headers(backend, &page)? {
            let location = recorded_directory(&h).map(|cwd| Location::new(h.host.as_deref(), cwd));
            let directory = location.as_ref().map(Location::key).unwrap_or_default();
            if matches!(scope, Some(ResumeScope::Directory(key)) if *key != directory) {
                continue;
            }
            if worktrees && seen.contains(&directory) {
                continue;
            }
            let directory_match = worktrees && directory.to_lowercase().contains(&needle);
            let project = if query.filters.contains_key("project")
                || (!needle.is_empty() && !directory_match && !hits.contains_key(&h.id))
            {
                // Archive details describe the last cwd. Resume targets the start cwd.
                let project = if scope.is_none() {
                    agent_proto::agents::checkout_location(h.host.as_deref(), h.cwd.as_deref())
                        .and_then(|loc| projects::for_cwd(projects, &loc))
                } else {
                    location
                        .as_ref()
                        .and_then(|loc| projects::for_cwd(projects, loc))
                };
                project.map_or("", |p| p.name.as_str())
            } else {
                ""
            };
            if worktrees && !directory_match && !project.to_lowercase().contains(&needle) {
                continue;
            }
            let outcome = sessions.outcome(&h);
            if !filters_match(query, &h, project, &directory, &outcome) {
                continue;
            }
            let mut hit = hits.remove(&h.id);
            let needs_entry = !worktrees
                && !needle.is_empty()
                && hit.is_none()
                && !record_matches(&h, &needle, project, &directory, &outcome);
            if needs_entry && !scoped {
                continue;
            }
            if scope.is_some() {
                if sessions.resume_plan(&h).is_err() {
                    continue;
                }
            } else if sessions.may_be_live(&h) {
                continue;
            }
            if needs_entry {
                if searched_runs >= MAX_RUNS {
                    // Still consider older metadata matches, even after the entry budget.
                    partial = true;
                    continue;
                }
                still_wanted(request)?;
                searched_runs += 1;
                let (found, truncated) = run_hit(request, backend, &h.id, query.text.trim())?;
                partial |= truncated;
                hit = found;
                if hit.is_none() {
                    continue;
                }
            }
            if column.is_none() && rows.len() + runs.len() == MAX_RUNS {
                partial = true;
                break 'pages;
            }
            if worktrees {
                seen.insert(directory.clone());
                rows.push(row(
                    directory.clone(),
                    directory.clone(),
                    h.title,
                    HistoryAction::ResumeSearch {
                        scope: ResumeScope::Directory(directory),
                        query: Default::default(),
                    },
                ));
                continue;
            }
            runs.push(MatchedRun {
                header: h,
                hit,
                directory,
                outcome,
            });
            if scope.is_some()
                && let Some(location) = location
            {
                destinations.push(location);
            }
        }
        // Keep only the best page of matches. Stable ties stay newest stored first.
        if let Some(column) = column {
            runs.sort_by_cached_key(|run| {
                let value = column(run);
                (value.is_empty(), value.to_lowercase())
            });
            partial |= runs.len() > MAX_RUNS;
            runs.truncate(MAX_RUNS);
        }
        if !page.truncated {
            break;
        }
        if scanned >= MAX_HEADERS {
            partial = true;
            break;
        }
        let Some(DataValue::Int(last)) = page.rows.last().and_then(|row| row.first()) else {
            return Err("Missing archive cursor".into());
        };
        next = headers
            .clone()
            .filter(if order == SortDir::Asc {
                Pred::gt("id", *last)
            } else {
                Pred::lt("id", *last)
            })
            .limit(MAX_FETCH_ROWS.min((MAX_HEADERS - scanned) as u32));
    }
    let mut archive = BTreeMap::new();
    let mut previews = BTreeMap::new();
    let now = agent_proto::agents::now_ms();
    for run in runs {
        if let Some(Hit {
            preview: Preview::Entry(id),
            ..
        }) = &run.hit
        {
            previews.insert(*id, rows.len());
        }
        rows.push(run_row(
            run,
            scope.is_some(),
            &mut archive,
            now,
            &query.text,
        ));
    }
    label_destinations(&mut rows, &destinations);
    add_previews(request, backend, &mut rows, previews, &query.text)?;
    let status = match scope {
        Some(_) if rows.is_empty() => "No matching resumable agents",
        Some(ResumeScope::Worktrees) => "Recorded directories · Enter chooses a worktree",
        Some(ResumeScope::Directory(_)) => "Search this directory · Enter resumes in a new pane",
        Some(ResumeScope::All) => "Search history or use worktree:… · Enter resumes in a new pane",
        None if rows.is_empty() => "No matching archived agents",
        None => "Ended runs · all stored hosts and sessions",
    };
    Ok(HistoryReply::Rows {
        rows,
        archive,
        status: if partial {
            format!("Partial results · {status}")
        } else {
            status.into()
        },
    })
}

fn run_row(
    run: MatchedRun,
    resume: bool,
    archive: &mut BTreeMap<String, ArchiveColumns>,
    now: i64,
    text: &str,
) -> HistoryRow {
    let MatchedRun {
        header: h,
        hit,
        directory,
        outcome,
    } = run;
    let age = agent_proto::agents::short_age(now, h.ended_at_ms.unwrap_or(h.started_at_ms));
    let (label, mut description, action) = if resume {
        let mut description = h.kind;
        if !h.settings.is_empty() {
            description.push_str(" · ");
            description.push_str(&h.settings.summary());
        }
        description.push_str(&format!(" · {} · {outcome}", h.yinz_session_name));
        if !directory.is_empty() {
            description.push_str(&format!(" · {directory}"));
        }
        let name = if h.title.is_empty() || h.title == "agent run" {
            &h.session_id
        } else {
            &h.title
        };
        (
            format!("{name} · {age}"),
            description,
            HistoryAction::Resume { id: h.id.clone() },
        )
    } else {
        archive.insert(
            h.id.clone(),
            ArchiveColumns {
                provider: h.kind,
                settings: h.settings,
                session: h.yinz_session_name,
                outcome,
                age,
            },
        );
        let action = match &hit {
            Some(hit) => HistoryAction::Hit {
                id: h.id.clone(),
                revision: hit.revision,
            },
            None => run_action(&h.id, None),
        };
        (h.title, directory, action)
    };
    if hit.is_none()
        && let Some(summary) = &h.summary
        && !summary.text.trim().is_empty()
    {
        if !description.is_empty() {
            description.push_str(" · ");
        }
        description.push_str(&history::snippet(&summary.text, text));
    }
    let mut row = row(h.id, label, description, action);
    if let Some(Hit {
        preview: Preview::Tool(snippet),
        ..
    }) = &hit
    {
        add_snippet(&mut row, snippet);
    }
    row
}

/// Descriptions can be clipped after the preview. Keep enough of the path
/// in the wrapping label to distinguish the visible choices on each host.
fn label_destinations(rows: &mut [HistoryRow], destinations: &[Location]) {
    for (row, location) in rows.iter_mut().zip(destinations) {
        let mut suffix = location.path.as_str();
        for (slash, _) in location.path.rmatch_indices('/') {
            let candidate = &location.path[slash..];
            if candidate == "/" {
                break;
            }
            if destinations.iter().any(|other| {
                other.host == location.host && other != location && other.path.ends_with(candidate)
            }) {
                continue;
            }
            suffix = &candidate[1..];
            break;
        }
        let target = location
            .host
            .as_ref()
            .map_or_else(|| suffix.to_owned(), |host| format!("@{host}:{suffix}"));
        let same_folder = destinations
            .iter()
            .filter(|other| *other == location)
            .count();
        if same_folder > 1 {
            let id = agent_proto::agents::short_run_id(&row.id);
            row.label = format!("{id} · {target} · {}", row.label);
        } else if suffix.contains('/') {
            // Keep the distinguishing component ahead of even a long title.
            row.label = format!("{target} · {}", row.label);
        } else {
            row.label.push_str(&format!(" · {target}"));
        }
    }
}

fn add_snippet(row: &mut HistoryRow, snippet: &str) {
    row.description = if row.description.is_empty() {
        snippet.to_owned()
    } else if matches!(row.action, HistoryAction::Resume { .. }) {
        format!("{snippet} · {}", row.description)
    } else {
        // A long preview fills the lines below the table. Keep the worktree ahead of it.
        format!("{} · {snippet}", row.description)
    };
}

fn add_previews(
    request: &AgentRequest,
    backend: &Reader<'_>,
    rows: &mut [HistoryRow],
    previews: BTreeMap<i64, usize>,
    text: &str,
) -> Result<(), String> {
    if previews.is_empty() {
        return Ok(());
    }
    let mut query = FetchRequest::entity(rows::ENTRY_ENTITY)
        .filter(Pred::is_in("id", previews.keys().copied()))
        .select(["id", "text"])
        .limit(MAX_RUNS as u32);
    loop {
        still_wanted(request)?;
        let page = backend.fetch(&query)?;
        for row in page.rows {
            if let [DataValue::Int(id), DataValue::Text(value)] = row.as_slice()
                && let Some(index) = previews.get(id)
            {
                add_snippet(&mut rows[*index], &history::snippet(value, text));
            }
        }
        let Some(cursor) = page.next_cursor else {
            break;
        };
        query = query.after_id(cursor);
    }
    Ok(())
}
