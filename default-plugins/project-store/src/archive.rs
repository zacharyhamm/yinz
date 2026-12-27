use crate::{ProjectStore, Registry};
use agent_proto::agents::{rows, AgentRun, AgentRunHeader, RunEntry};
use agent_proto::run_history::{self, EntryPage, Filter, Found, RootScope};
use project_data::store::Backend;
use yinz_plugin_sdk::types::plugin_data::{FetchRequest, Pred};

#[derive(Debug, Default, Clone, Copy)]
pub enum Timeline {
    /// If the newest window yields no readable entries and `page.earlier` is true,
    /// start at `Timeline::From(0)` and follow the forward pages to read older entries.
    #[default]
    Newest,
    From(u64),
    Around(u64),
}

#[derive(Debug)]
pub struct RunListing {
    pub runs: Vec<AgentRunHeader>,
    pub next_offset: Option<u32>,
}

#[derive(Debug)]
pub struct RunDetail {
    pub run: AgentRunHeader,
    pub page: EntryPage,
}

#[derive(Debug)]
pub struct Predecessors {
    pub anchor: AgentRunHeader,
    pub runs: Vec<AgentRunHeader>,
    pub diagnostic: Option<String>,
}

impl ProjectStore<'_, '_> {
    fn archive_filter(&self, filter: Filter, project: Option<&str>) -> Result<Filter, String> {
        let Some(name) = project else {
            return Ok(filter);
        };
        if filter.root.is_some() {
            return Err("choose either a named project or an explicit root filter".into());
        }
        self.require_host()?;
        Ok(Filter {
            root: Some(self.project_scope(&self.list()?, name)?),
            ..filter
        })
    }

    fn require_host(&self) -> Result<(), String> {
        if self.host_id.is_empty() {
            return Err("project history requires the current host identity".into());
        }
        Ok(())
    }

    /// The folder and machine whose runs belong to a registered project.
    pub(crate) fn project_scope(
        &self,
        registry: &Registry,
        name: &str,
    ) -> Result<RootScope, String> {
        let project = registry
            .get(name)
            .ok_or_else(|| format!("unknown project {name}; use project-list"))?;
        self.require_host()?;
        Ok(RootScope::new(&project.root, self.host_id.clone()))
    }

    /// List runs with an optional named project or an explicit root filter.
    pub fn runs(
        &self,
        filter: Filter,
        project: Option<&str>,
        offset: u32,
        limit: Option<u32>,
    ) -> Result<RunListing, String> {
        let filter = self.archive_filter(filter, project)?;
        let page = run_history::list_runs(
            &self.backend,
            &filter,
            limit.unwrap_or(20) as usize,
            offset as usize,
        )?;
        let next_offset = if page.more {
            Some(
                u32::try_from(page.scanned)
                    .ok()
                    .and_then(|scanned| offset.checked_add(scanned))
                    .filter(|next| *next > offset)
                    .ok_or("cannot finish run pagination: offset cannot advance")?,
            )
        } else {
            None
        };
        Ok(RunListing {
            runs: page.headers,
            next_offset,
        })
    }

    fn load_run(&self, id: &str) -> Result<Option<AgentRun>, String> {
        let fetched = self.backend.fetch(&rows::run_by_id_request(id))?;
        Ok(rows::runs_from_rows(&fetched).into_iter().next())
    }

    fn require_run(&self, id: &str) -> Result<AgentRun, String> {
        self.load_run(id)?
            .ok_or_else(|| format!("no such run {id}"))
    }

    pub fn run(
        &self,
        id: &str,
        timeline: Timeline,
        limit: Option<u32>,
    ) -> Result<RunDetail, String> {
        let limit = (limit.unwrap_or(20) as usize).clamp(1, run_history::MAX_PAGE_ENTRIES);
        let from = match timeline {
            Timeline::Newest => None,
            Timeline::From(revision) | Timeline::Around(revision) => {
                i64::try_from(revision)
                    .map_err(|_| format!("archive revision {revision} is out of range"))?;
                Some(match timeline {
                    Timeline::Around(_) => run_history::anchored_from(revision)
                        .max(revision.saturating_sub((limit - 1) as u64)),
                    _ => revision,
                })
            },
        };
        let run = self.require_run(id)?;
        let header = run.header();
        let mut page = run_history::entry_page(&self.backend, id, from, limit)?;
        let scanned_revision = self.backend.last_entry_revision.get();
        if page.total == 0 && scanned_revision.is_none() && !run.entries.is_empty() {
            page = inline_page(run.entries, from, limit);
        } else if from.is_none()
            && page.entries.is_empty()
            && let Some(oldest) = scanned_revision
        {
            page.earlier = self.backend.count(
                &FetchRequest::entity(rows::ENTRY_ENTITY)
                    .filter(Pred::eq("run_id", id))
                    .filter(Pred::lt("revision", oldest)),
            )? > 0;
        } else if let Some(from) = from
            && page.entries.is_empty()
            && let Some(last) = scanned_revision.filter(|last| *last >= from as i64)
            && last < i64::MAX
        {
            let after = self.backend.count(
                &FetchRequest::entity(rows::ENTRY_ENTITY)
                    .filter(Pred::eq("run_id", id))
                    .filter(Pred::gt("revision", last)),
            )?;
            page.next_revision = (after > 0).then_some(last as u64 + 1);
        }
        // Even the shortened lead-in can fill the store or preview byte budget.
        // In that case start on the requested revision and leave out the context.
        if let Timeline::Around(revision) = timeline
            && page.next_revision.is_some_and(|next| next <= revision)
        {
            return self.run(id, Timeline::From(revision), Some(limit as u32));
        }
        Ok(RunDetail { run: header, page })
    }

    pub fn predecessors(&self, id: &str) -> Result<Predecessors, String> {
        let anchor = self.require_run(id)?.header();
        let (runs, diagnostic) = run_history::predecessors(&anchor, |previous| {
            Ok(self.load_run(previous)?.map(|run| run.header()))
        });
        Ok(Predecessors {
            anchor,
            runs,
            diagnostic: (!diagnostic.is_empty()).then_some(diagnostic),
        })
    }

    /// Search with an optional named project or an explicit root filter.
    pub fn search(
        &self,
        filter: Filter,
        project: Option<&str>,
        run_id: Option<&str>,
        query: &str,
        regex: bool,
        limit: Option<u32>,
    ) -> Result<Found, String> {
        if query.is_empty() || (!regex && query.trim().is_empty()) {
            return Err("query is required".into());
        }
        let filter = self.archive_filter(filter, project)?;
        run_history::search(
            &self.backend,
            &filter,
            run_id,
            query,
            regex,
            limit.unwrap_or(25) as usize,
        )
    }
}

fn inline_page(mut entries: Vec<RunEntry>, from: Option<u64>, limit: usize) -> EntryPage {
    entries.sort_by_key(|entry| entry.revision);
    let total = entries.len() as u64;
    let start = match from {
        Some(from) => entries.partition_point(|entry| entry.revision < from),
        None => entries.len().saturating_sub(limit),
    };
    let available = entries.len() - start;
    entries.drain(..start);
    entries.truncate(limit);
    let exact = from.is_some() && limit == 1;
    let mut truncated_revisions = Vec::new();
    if !exact {
        truncated_revisions.extend(
            entries
                .iter()
                .filter(|entry| entry.text.chars().count() > run_history::ENTRY_TEXT_CHARS)
                .map(|entry| entry.revision),
        );
    }
    let cut = run_history::budget(&mut entries, from.is_none(), exact);
    truncated_revisions.retain(|revision| entries.iter().any(|entry| entry.revision == *revision));
    let next_revision = if from.is_some() && entries.len() < available {
        entries
            .last()
            .and_then(|entry| entry.revision.checked_add(1))
            .filter(|revision| i64::try_from(*revision).is_ok())
    } else {
        None
    };
    EntryPage {
        entries,
        total,
        truncated_revisions,
        next_revision,
        earlier: start > 0 || (from.is_none() && cut),
    }
}
