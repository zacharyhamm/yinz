//! Bounds imposed by the host's reply projections on otherwise reusable types.

use anyhow::{ensure, Context, Result};
use std::collections::BTreeMap;
use yinz_types::{
    command::PaneTarget,
    data::{PaneContents, PaneInfo, SessionListSnapshot, TabInfo},
    internal_ids::ClientId,
    multipane::MultipaneInfo,
    pane_tabs::PaneTabsInfo,
    plugin_data::{DataRows, DataValue},
    position::CellCoordinates,
    program_status::{ProgramState, ProgramStatusRecord},
};

use crate::TypedReply;

pub(crate) fn validate(reply: &TypedReply) -> Result<()> {
    match reply {
        TypedReply::CellPixelSize(Some(size)) => {
            for (axis, value) in [("width", size.width), ("height", size.height)] {
                ensure!(value != 0, "{axis} must be nonzero");
                fits_u32(axis, value)?;
            }
        },
        TypedReply::PaneInfo(Some(pane)) => validate_pane(pane)?,
        TypedReply::TabInfo(Some(tab)) => validate_tab(tab)?,
        TypedReply::Scrollback(Some(contents)) => validate_scrollback(contents)?,
        TypedReply::PaneTabs(Some(group)) => validate_pane_tabs(group)?,
        TypedReply::Multipane(info) | TypedReply::NullableMultipane(Some(info)) => {
            validate_split(info)?;
        },
        TypedReply::SessionList(session) => validate_sessions(session)?,
        TypedReply::AgentProviders(providers) => {
            for (index, provider) in providers.iter().enumerate() {
                if let Some(input) = &provider.input {
                    ensure!(
                        matches!(input.newline.as_str(), "\n" | "\r" | "\r\n"),
                        "[{index}].input.newline must be LF, CR or CRLF"
                    );
                }
            }
        },
        TypedReply::ResolvedProject(Some(project)) => {
            ensure!(project.root.is_some(), "root must be a string");
        },
        _ => {},
    }
    Ok(())
}

fn fits_u32(field: &str, value: usize) -> Result<()> {
    ensure!(u32::try_from(value).is_ok(), "{field} is outside u32 range");
    Ok(())
}

fn validate_cursor(field: &str, cursor: Option<CellCoordinates>) -> Result<()> {
    if let Some(cursor) = cursor {
        ensure!(
            i64::try_from(cursor.x).is_ok(),
            "{field}[0] is outside i64 range"
        );
        ensure!(
            i64::try_from(cursor.y).is_ok(),
            "{field}[1] is outside i64 range"
        );
    }
    Ok(())
}

fn validate_tab(tab: &TabInfo) -> Result<()> {
    for (field, value) in [
        ("tab_id", tab.tab_id.get()),
        ("position", tab.position.get()),
        ("viewport_rows", tab.viewport_rows.get()),
        ("viewport_columns", tab.viewport_columns.get()),
        ("display_area_rows", tab.display_area_rows.get()),
        ("display_area_columns", tab.display_area_columns.get()),
        ("panes_to_hide", tab.panes_to_hide),
        (
            "selectable_tiled_panes_count",
            tab.selectable_tiled_panes_count,
        ),
        (
            "selectable_floating_panes_count",
            tab.selectable_floating_panes_count,
        ),
    ] {
        fits_u32(field, value)?;
    }
    Ok(())
}

fn validate_pane(pane: &PaneInfo) -> Result<()> {
    let outer = pane.geometry.outer;
    let content = pane.geometry.content;
    for (field, value) in [
        ("pane_x", outer.x.get()),
        ("pane_y", outer.y.get()),
        ("pane_rows", outer.rows.get()),
        ("pane_columns", outer.columns.get()),
        ("pane_content_x", content.x.get()),
        ("pane_content_y", content.y.get()),
        ("pane_content_rows", content.rows.get()),
        ("pane_content_columns", content.columns.get()),
    ] {
        fits_u32(field, value)?;
    }
    validate_cursor("cursor_coordinates_in_pane", pane.geometry.cursor)?;
    unique_clients("index_in_pane_group", &pane.index_in_pane_group)?;
    for index in pane.index_in_pane_group.values() {
        fits_u32("index_in_pane_group", *index)?;
    }

    if let PaneTarget::Bubblewrap { root } = &pane.process.target {
        ensure!(
            root.to_str().is_some(),
            "target.Bubblewrap.root must be UTF-8"
        );
    }
    if let Some(pane_tabs) = &pane.pane_tabs {
        validate_pane_tabs(pane_tabs).context("pane_tabs")?;
    }
    if let Some(multipane) = &pane.multipane {
        validate_split(multipane).context("multipane")?;
    }
    let view = &pane.process.program_status;
    if let Some(record) = &view.current {
        validate_status(record).context("program_status.current")?;
    }
    for (index, record) in view.records.iter().enumerate() {
        validate_status(record).with_context(|| format!("program_status.records[{index}]"))?;
    }
    Ok(())
}

fn validate_pane_tabs(group: &PaneTabsInfo) -> Result<()> {
    for (index, slot) in group.tabs.iter().enumerate() {
        if let Some(cwd) = &slot.descriptor.initial_cwd {
            ensure!(
                cwd.to_str().is_some(),
                "tabs[{index}].descriptor.initial_cwd must be UTF-8"
            );
        }
    }
    Ok(())
}

fn validate_split(info: &MultipaneInfo) -> Result<()> {
    info.split
        .validate()
        .map_err(anyhow::Error::msg)
        .context("split.ratio")
}

fn validate_status(record: &ProgramStatusRecord) -> Result<()> {
    let state = record
        .state
        .context("state must report a concrete program state")?;
    if let Some(progress) = record.progress {
        ensure!(
            progress <= 100 && matches!(state, ProgramState::Working | ProgramState::Blocked),
            "progress must be 0 through 100 and requires Working or Blocked"
        );
    }
    ensure!(
        record.kind.is_none() || state == ProgramState::Blocked,
        "kind requires Blocked"
    );
    Ok(())
}

fn validate_scrollback(contents: &PaneContents) -> Result<()> {
    validate_cursor("cursor", contents.cursor)?;
    if let Some(selection) = &contents.selected_text {
        for (field, position) in [("start", selection.start), ("end", selection.end)] {
            ensure!(
                i64::try_from(position.line).is_ok(),
                "selected_text.{field}.line is outside i64 range"
            );
            ensure!(
                i64::try_from(position.column).is_ok(),
                "selected_text.{field}.column is outside i64 range"
            );
        }
    }
    Ok(())
}

fn validate_sessions(snapshot: &SessionListSnapshot) -> Result<()> {
    for (index, session) in snapshot.live_sessions.iter().enumerate() {
        let scope = || format!("live_sessions[{index}]");
        fits_u32("connected_clients", session.connected_clients).with_context(scope)?;
        ensure!(
            session.creation_time.subsec_nanos() == 0,
            "live_sessions[{index}].creation_time.nanos must be zero"
        );
        unique_clients("tab_history", &session.tab_history).with_context(scope)?;
        unique_clients("pane_history", &session.pane_history).with_context(scope)?;
        for id in session.tab_history.values().flatten() {
            fits_u32("tab_history tab ID", id.get()).with_context(scope)?;
        }
        for (position, panes) in &session.panes.panes {
            fits_u32("panes.panes tab position", position.get()).with_context(scope)?;
            for (pane_index, pane) in panes.iter().enumerate() {
                validate_pane(pane).with_context(|| {
                    format!("live_sessions[{index}].panes.panes.{position}[{pane_index}]")
                })?;
            }
        }
        for (tab_index, tab) in session.tabs.iter().enumerate() {
            validate_tab(tab)
                .with_context(|| format!("live_sessions[{index}].tabs[{tab_index}]"))?;
        }
    }
    for (index, (_, age)) in snapshot.resurrectable_sessions.iter().enumerate() {
        ensure!(
            age.subsec_nanos() == 0,
            "resurrectable_sessions[{index}][1].nanos must be zero"
        );
    }
    Ok(())
}

fn unique_clients<T>(field: &str, map: &BTreeMap<ClientId, T>) -> Result<()> {
    // ClientId orders by numeric identity first, so collisions are adjacent.
    let mut previous = None;
    for id in map.keys().map(|id| id.get()) {
        ensure!(
            previous != Some(id),
            "{field} contains duplicate wire client ID {id}"
        );
        previous = Some(id);
    }
    Ok(())
}

pub(crate) fn validate_finite_reals(reply: &TypedReply) -> Result<()> {
    match reply {
        TypedReply::DataFetch(rows) => validate_rows(rows, "rows"),
        TypedReply::DataWatch(handle) => validate_rows(&handle.rows, "rows.rows"),
        TypedReply::DataCatalog(entities) => {
            for (entity, info) in entities.iter().enumerate() {
                for (attribute, attr) in info.def.attrs.iter().enumerate() {
                    if let Some(value) = &attr.default {
                        finite_real(value).with_context(|| {
                            format!("[{entity}].def.attrs[{attribute}].default.Real")
                        })?;
                    }
                }
            }
            Ok(())
        },
        _ => Ok(()),
    }
}

fn validate_rows(rows: &DataRows, field: &str) -> Result<()> {
    for (row, values) in rows.rows.iter().enumerate() {
        for (column, value) in values.iter().enumerate() {
            finite_real(value).with_context(|| format!("{field}[{row}][{column}].Real"))?;
        }
    }
    Ok(())
}

fn finite_real(value: &DataValue) -> Result<()> {
    ensure!(
        !matches!(value, DataValue::Real(real) if !real.is_finite()),
        "Real must be finite"
    );
    Ok(())
}
