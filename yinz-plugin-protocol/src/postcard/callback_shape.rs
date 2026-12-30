//! Serde accepts positional structs, ignores extra fields and supplies None
//! for absent nullable fields. Preserve the v1 named record contract while
//! borrowing each field's text. The native decoder checks the field types.
use crate::TypedReply;
use anyhow::{ensure, Context, Result};
use serde_json::value::RawValue;
use std::collections::BTreeMap;

type Fields<'a> = BTreeMap<String, &'a RawValue>;

fn fields<'a>(text: &'a str, allowed: &[&str]) -> Result<Fields<'a>> {
    let fields: Fields<'a> = serde_json::from_str(text).context("expected a named record")?;
    for key in fields.keys() {
        ensure!(
            allowed.contains(&key.as_str()),
            "unexpected reply field {key}"
        );
    }
    Ok(fields)
}

fn records(text: &str) -> Result<Vec<&RawValue>> {
    serde_json::from_str(text).context("expected reply records")
}

// Serde also accepts {"Variant":null} for a unit variant. The native
// decoder has already checked the name, so only the JSON type remains.
fn unit_enum(value: &RawValue) -> Result<()> {
    ensure!(value.get().starts_with('"'), "expected a string enum");
    Ok(())
}

pub(super) fn check(reply: &TypedReply, text: &str) -> Result<()> {
    match reply {
        TypedReply::PluginIds(ids) => {
            let ids_wire = fields(
                text,
                &[
                    "plugin_id",
                    "yinz_pid",
                    "initial_cwd",
                    "client_id",
                    "hostname",
                    "host_id",
                    "max_session_name_bytes",
                    "session_incarnation",
                ],
            )?;
            if ids.session_incarnation.is_some() {
                fields(
                    ids_wire["session_incarnation"].get(),
                    &["id", "legacy_session"],
                )?;
            }
        },
        TypedReply::PluginInfo(Some(_)) => {
            fields(text, &["pluginId", "background", "pane"])?;
        },
        TypedReply::CellPixelSize(Some(_)) => {
            fields(text, &["width", "height"])?;
        },
        TypedReply::PluginCheck(report) => {
            let check = fields(
                text,
                &[
                    "diagnostics",
                    "outline",
                    "permissions",
                    "warnings",
                    "formatted_source",
                    "pane",
                ],
            )?;
            ensure!(
                check.contains_key("formatted_source") == report.formatted_source.is_some()
                    && check.contains_key("pane") == report.pane.is_some(),
                "expected omitted optional fields"
            );
            for entry in records(check["outline"].get())? {
                let outline = fields(entry.get(), &["line", "kind", "text"])?;
                unit_enum(outline["kind"])?;
            }
            for permission in records(check["permissions"].get())? {
                unit_enum(permission)?;
            }
        },
        TypedReply::Notifications(_) => {
            for entry in records(text)? {
                let item = fields(
                    entry.get(),
                    &["id", "message", "received_at_unix_ms", "outcome"],
                )?;
                if let Some(outcome) = item.get("outcome").filter(|o| o.get() != "null") {
                    let resolution = fields(
                        outcome.get(),
                        &[
                            "original",
                            "title",
                            "body",
                            "delivery",
                            "suppressed",
                            "fallback_reason",
                        ],
                    )?;
                    ensure!(
                        resolution.contains_key("fallback_reason"),
                        "missing fallback_reason"
                    );
                    let original = fields(
                        resolution["original"].get(),
                        &[
                            "id",
                            "received_at_unix_ms",
                            "source",
                            "pane_id",
                            "plugin_id",
                            "title",
                            "body",
                            "delivery",
                        ],
                    )?;
                    ensure!(
                        original.contains_key("pane_id") && original.contains_key("plugin_id"),
                        "missing notification source IDs"
                    );
                    unit_enum(resolution["delivery"])?;
                    unit_enum(original["delivery"])?;
                    unit_enum(original["source"])?;
                }
            }
        },
        _ => {},
    }
    Ok(())
}
