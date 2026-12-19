use crate::{Host, State};
use agent_proto::{
    agents,
    pane_operations::{plan_swap, PaneDirection, PanePosition},
    panes,
    projects::{self, Probed, Project, Registry},
    store::{self, Backend},
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use yinz_plugin_protocol::TypedReply;
use yinz_tile::prelude::*;

/// Run one `agent_action` operation and return its reply data.
///
/// `caller` is the pane the request came from. The caller checks who may ask. State changes only
/// after the store accepted the write it mirrors, and closed tabs are pruned by [`State`] alone.
pub fn operation(
    state: &mut State,
    repositories: &Probed,
    host: &mut impl Host,
    backend: &impl Backend,
    op: &str,
    args: &Value,
    caller: Option<PaneId>,
) -> Result<Value> {
    let TypedReply::SessionList(list) = host.command(PluginCommand::GetSessionList)? else {
        return Err(unexpected("GetSessionList"));
    };
    let session = list
        .live_sessions
        .into_iter()
        .find(|session| session.is_current_session)
        .ok_or_else(|| anyhow!("current session is unavailable"))?;
    if !state.bootstrapped()
        || state.snapshot().panes.is_none()
        || state.owner().yinz_session_name != session.name
    {
        // Rows written now could land under a name this session no longer has.
        return Err(anyhow!(
            "agent-service has not caught up with the current session; try again"
        ));
    }
    match op {
        "context" => context(state, repositories, host, backend, &session, args, caller),
        "agent_register" => register(state, host, backend, args),
        "project_assign" | "project_open" => {
            assign(state, host, backend, args, op == "project_open")
        },
        "project_config_read" | "project_config_write" => {
            let (registry, _) = registry(backend)?;
            let directory = registry
                .get(text(args, "project")?)
                .ok_or_else(|| anyhow!("unknown project; use project-list"))?
                .root
                .clone()
                .into();
            let command = if op == "project_config_read" {
                PluginCommand::ProjectConfigRead { directory }
            } else {
                let expected = match args.get("expected") {
                    None => {
                        return Err(anyhow!(
                            "expected source is required (null for an absent file)"
                        ))
                    },
                    Some(Value::Null) => None,
                    Some(Value::String(source)) => Some(source.clone()),
                    Some(_) => return Err(anyhow!("expected must be a string or null")),
                };
                PluginCommand::ProjectConfigWrite {
                    directory,
                    source: text(args, "source")?.to_owned(),
                    expected,
                }
            };
            match host.command(command)? {
                TypedReply::ProjectConfig(config) => {
                    serde_json::to_value(config).context("serializing project configuration")
                },
                _ => Err(unexpected("project configuration")),
            }
        },
        "plugin_reload" => {
            let url = text(args, "url")?;
            let command = PluginCommand::GetPluginIdsForUrl(url.to_owned());
            let TypedReply::Plugins(running) = host.command(command)? else {
                return Err(unexpected("GetPluginIdsForUrl"));
            };
            if running.is_empty() {
                host.command(PluginCommand::LoadNewPlugin {
                    url: url.to_owned(),
                    config: BTreeMap::new(),
                    load_in_background: true,
                    skip_plugin_cache: true,
                    cwd: None,
                })?;
            }
            for id in &running {
                host.command(PluginCommand::ReloadPlugin(*id))?;
            }
            Ok(json!({"url": url, "reloaded": running, "dispatched": true}))
        },
        "pane_rerun" => {
            let id = terminal(args)?;
            let process = pane_info(host, id)?.process;
            if !process.is_held {
                return Err(anyhow!("pane is not a held command"));
            }
            if let Some(error) = process.restart_error {
                return Err(anyhow!(error));
            }
            host.command(PluginCommand::RerunCommandPane(id))?;
            Ok(json!({"pane_id": id, "dispatched": true}))
        },
        "pane_move_to_tab" => {
            let pane = pane_id(args, "pane_id", "invalid pane: ")?;
            find(&session, pane)?;
            let tab = tab_id(args, u64::MAX)?;
            if !session.tabs.iter().any(|open| open.tab_id == tab) {
                return Err(anyhow!("tab is unavailable"));
            }
            let command = PluginCommand::BreakPanesToTabWithId(vec![pane], tab, false);
            match host.command(command)? {
                TypedReply::NullableTabId(Some(tab)) => Ok(json!({"pane_id": pane, "tab_id": tab})),
                TypedReply::NullableTabId(None) => Err(anyhow!("could not move pane to tab")),
                _ => Err(unexpected("BreakPanesToTabWithId")),
            }
        },
        "pane_swap" => {
            let first = pane_id(args, "first", "invalid first pane: ")?;
            let second = pane_id(args, "second", "invalid second pane: ")?;
            let direction =
                plan_swap(&positions(&session), first, second).map_err(|error| anyhow!(error))?;
            let direction = match direction {
                PaneDirection::Left => Direction::Left,
                PaneDirection::Right => Direction::Right,
                PaneDirection::Up => Direction::Up,
                PaneDirection::Down => Direction::Down,
            };
            host.command(PluginCommand::MovePaneWithPaneIdInDirection(
                first, direction,
            ))?;
            Ok(json!({"first": first, "second": second, "dispatched": true}))
        },
        "pane_pin" | "pane_unpin" => {
            let pane = pane_id(args, "pane_id", "invalid pane ID: ")?;
            if !find(&session, pane)?.focus.is_floating {
                return Err(anyhow!("only floating panes can be pinned"));
            }
            host.command(PluginCommand::SetFloatingPanePinned(pane, op == "pane_pin"))?;
            Ok(json!({"pane_id": pane, "dispatched": true}))
        },
        // `Runs` repairs history, and the driver has to route the two repair operations to it.
        _ => Err(anyhow!("unknown agent operation {op}")),
    }
}

fn context(
    state: &State,
    repositories: &Probed,
    host: &mut impl Host,
    backend: &impl Backend,
    session: &SessionInfo,
    args: &Value,
    caller: Option<PaneId>,
) -> Result<Value> {
    let (registry, _) = registry(backend)?;
    let selected = terminal(args).ok().or(match caller {
        Some(PaneId::Terminal(id)) => Some(id),
        _ => None,
    });
    let mut candidates: Vec<_> = state.all_panes().cloned().collect();
    let mut pane = None;
    if let Some(id) = selected {
        // The view can be older than the pane, so describe the pane as it is now.
        let live = live_pane(state, host, id)?;
        match candidates.iter_mut().find(|pane| pane.pane_id == id.get()) {
            Some(previous) => previous.clone_from(&live),
            None => candidates.push(live.clone()),
        }
        pane = Some(live);
    }
    let tab = pane
        .as_ref()
        .and_then(|pane| pane.tab.as_ref())
        .map(|(id, _)| *id);
    let project = tab
        .and_then(|tab| state.snapshot().tab_projects.get(&tab).cloned())
        .or_else(|| {
            let at = pane.as_ref()?.checkout_location()?;
            projects::label_for_cwd(repositories, &registry, &at)
        });
    let services: BTreeMap<_, Vec<_>> = ["agent-service", "project-store"]
        .into_iter()
        .map(|name| {
            let location = format!("yinz:{name}");
            let running = session
                .plugins
                .iter()
                .filter(|(_, plugin)| plugin.location == location)
                .map(|(id, _)| *id)
                .collect();
            (name, running)
        })
        .collect();
    let mut missing = Vec::new();
    if pane.is_none() {
        missing.push("caller_pane");
    }
    if project.is_none() {
        missing.push("project");
    }
    let named = |wanted: fn(usize) -> bool| {
        services
            .iter()
            .filter(move |(_, running)| wanted(running.len()))
            .map(|(name, _)| *name)
    };
    missing.extend(named(|count| count == 0));
    let ambiguous: Vec<_> = named(|count| count > 1).collect();
    let root = project
        .as_ref()
        .and_then(|name| registry.get(name))
        .map(|project| &project.root);
    Ok(json!({
        "host_id": state.owner().host_id,
        "session": session.name,
        "pane": pane.map(panes::displayed),
        "tab_id": tab,
        "project": project,
        "root": root,
        "services": services,
        "missing": missing,
        "ambiguous": ambiguous,
        "pane_candidates": candidates.into_iter().map(panes::displayed).collect::<Vec<_>>(),
        "projects": registry.values().collect::<Vec<_>>(),
    }))
}

fn register(
    state: &mut State,
    host: &mut impl Host,
    backend: &impl Backend,
    args: &Value,
) -> Result<Value> {
    let id = terminal(args)?;
    let cwd = live_pane(state, host, id)?.cwd;
    let kind = text(args, "kind")?;
    if !agents::valid_kind(kind) {
        return Err(anyhow!(
            "kind must be 1 to 32 characters of a-z, 0-9, _ or -"
        ));
    }
    backend
        .apply(vec![agents::rows::latch_mutation(
            state.owner(),
            id.get(),
            kind,
        )])
        .map_err(|error| anyhow!("{error}"))?;
    state.record_manual_kind(id.get(), kind.to_owned());
    host.command(PluginCommand::SetPaneAgent {
        pane_id: PaneId::Terminal(id),
        agent: Some(agents::registered_agent(kind, cwd)),
    })?;
    Ok(json!({"pane_id": id, "kind": kind}))
}

fn assign(
    state: &mut State,
    host: &mut impl Host,
    backend: &impl Backend,
    args: &Value,
    open: bool,
) -> Result<Value> {
    let (registry, rows) = registry(backend)?;
    let name = text(args, "project")?;
    let project = registry
        .get(name)
        .ok_or_else(|| anyhow!("unknown project; use project-remember first"))?;
    let id = projects::row_ids(&rows)
        .get(name)
        .copied()
        .ok_or_else(|| anyhow!("project disappeared"))?;
    // The row stores this project's ID, so the project must still be the one that was read.
    let unchanged =
        projects::assert_projects(&rows, "name", &[name]).map_err(|error| anyhow!(error))?;
    if open {
        let tab = open_tab(host, args, project)?;
        commit(state, backend, unchanged, tab, name, id).map_err(|error| {
            anyhow!("opened tab {tab} but could not assign it, use project-assign: {error}")
        })
    } else {
        let tab = tab_id(args, u64::from(u32::MAX))?;
        if !state.has_tab(tab) {
            return Err(anyhow!("tab is unavailable"));
        }
        commit(state, backend, unchanged, tab, name, id)
    }
}

fn open_tab(host: &mut impl Host, args: &Value, project: &Project) -> Result<TabId> {
    let name = match args.get("tab_name") {
        None => Some(project.name.clone()),
        Some(Value::Null) => None,
        Some(Value::String(name)) => Some(name.clone()),
        Some(_) => return Err(anyhow!("tab_name must be a string")),
    };
    match host.command(PluginCommand::NewTab {
        name,
        cwd: Some(project.root.clone()),
    })? {
        TypedReply::NullableTabId(Some(tab)) => Ok(tab),
        TypedReply::NullableTabId(None) => Err(anyhow!("could not open project tab")),
        _ => Err(unexpected("NewTab")),
    }
}

fn commit(
    state: &mut State,
    backend: &impl Backend,
    unchanged: Mutation,
    tab: TabId,
    name: &str,
    project: DataRowId,
) -> Result<Value> {
    let owner = state.owner();
    let uid = json!([owner.host_id, owner.yinz_session_name, tab]).to_string();
    let put = Mutation::put(crate::state::ASSIGNMENT)
        .uid(uid)
        .set("host_id", owner.host_id.clone())
        .set("yinz_session_name", owner.yinz_session_name.clone())
        .set(
            "tab_id",
            i64::try_from(tab.get()).context("tab ID does not fit the store")?,
        )
        .set("project", name)
        .set("project_id", project.get())
        .build();
    backend
        .apply(vec![unchanged, put])
        .map_err(|error| anyhow!("{error}"))?;
    state.record_assignment(tab, name.to_owned());
    Ok(json!({"tab_id": tab, "project": name}))
}

/// The project registry, with the rows it was built from. A partial one is refused, because a
/// missing project would read as an unknown one.
fn registry(backend: &impl Backend) -> Result<(Registry, DataRows)> {
    let rows = backend
        .fetch(&store::project_list_request())
        .map_err(|error| anyhow!(error))?;
    if rows.truncated {
        return Err(anyhow!("project registry is incomplete"));
    }
    Ok((projects::from_rows(&rows), rows))
}

fn pane_info(host: &mut impl Host, id: TerminalId) -> Result<PaneInfo> {
    match host.command(PluginCommand::GetPaneInfo(PaneId::Terminal(id)))? {
        TypedReply::PaneInfo(info) => info.ok_or_else(|| anyhow!("terminal pane is unavailable")),
        _ => Err(unexpected("GetPaneInfo")),
    }
}

/// A pane as the host reports it now, in the tab and with the latch the state knows.
fn live_pane(state: &State, host: &mut impl Host, id: TerminalId) -> Result<agents::AgentPane> {
    let info = pane_info(host, id)?;
    let previous = state.all_panes().find(|pane| pane.pane_id == id.get());
    let mut pane = panes::agent_pane(&info, previous.and_then(|pane| pane.tab.clone()));
    pane.detected = previous.and_then(|pane| pane.detected.clone());
    Ok(pane)
}

fn find(session: &SessionInfo, id: PaneId) -> Result<&PaneInfo> {
    session
        .panes
        .panes
        .values()
        .flatten()
        .find(|pane| pane.id == id)
        .ok_or_else(|| anyhow!("pane is unavailable"))
}

fn positions(session: &SessionInfo) -> Vec<PanePosition> {
    session
        .tabs
        .iter()
        .flat_map(|tab| {
            let panes = session.panes.panes.get(&tab.position);
            panes.into_iter().flatten().map(|pane| PanePosition {
                id: pane.id,
                tab_position: Some(tab.position),
                x: pane.geometry.outer.x.get(),
                y: pane.geometry.outer.y.get(),
                columns: pane.geometry.outer.columns.get(),
                rows: pane.geometry.outer.rows.get(),
                visible: !pane.focus.is_suppressed,
                selectable: pane.focus.is_selectable,
                floating: pane.focus.is_floating,
                fullscreen: tab.is_fullscreen_active,
                floating_layer_visible: tab.are_floating_panes_visible,
            })
        })
        .collect()
}

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args.get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("{name} is required"))
}

fn number(args: &Value, name: &str, maximum: u64) -> Result<u64> {
    args.get(name)
        .and_then(Value::as_u64)
        .filter(|value| *value <= maximum)
        .ok_or_else(|| anyhow!("{name} is required"))
}

fn terminal(args: &Value) -> Result<TerminalId> {
    let id = number(args, "pane_id", u64::from(u32::MAX))?;
    Ok(TerminalId::new(
        u32::try_from(id).context("pane_id is required")?,
    ))
}

fn tab_id(args: &Value, maximum: u64) -> Result<TabId> {
    let id = number(args, "tab_id", maximum)?;
    Ok(TabId::new(
        usize::try_from(id).context("tab_id is required")?,
    ))
}

fn pane_id(args: &Value, name: &str, label: &str) -> Result<PaneId> {
    text(args, name)?
        .parse::<PaneId>()
        .map_err(|error| anyhow!("{label}{error}"))
}

fn unexpected(command: &str) -> anyError {
    anyhow!("unexpected reply to {command}")
}

#[cfg(test)]
#[path = "unit/operations.rs"]
mod tests;
