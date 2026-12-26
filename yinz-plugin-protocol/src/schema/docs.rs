//! Render the three owned regions from the final Draft 7 document.
use super::*;
use anyhow::bail;
use std::collections::BTreeMap;

pub(crate) const REGIONS: [&str; 3] = ["EventPayloads", "CommandArgs", "CommandReplies"];

fn variants(schema: &Value) -> Result<BTreeMap<&str, Option<&Value>>> {
    let mut rows = BTreeMap::new();
    for branch in schema["oneOf"]
        .as_array()
        .context("expected tagged union")?
    {
        if let Some(fields) = branch["properties"].as_object() {
            ensure!(
                fields.len() == 1
                    && branch["type"] == "object"
                    && branch["additionalProperties"] == false,
                "expected one closed tag"
            );
            for (name, body) in fields {
                ensure!(
                    branch["required"] == json!([name]),
                    "expected required {name}"
                );
                ensure!(
                    rows.insert(name.as_str(), Some(body)).is_none(),
                    "duplicate {name}"
                );
            }
        } else {
            ensure!(branch["type"] == "string", "expected unit tag");
            let names = match (branch.get("const"), branch.get("enum")) {
                (Some(tag), None) => std::slice::from_ref(tag),
                (None, Some(Value::Array(tags))) if !tags.is_empty() => tags.as_slice(),
                _ => bail!("ambiguous unit tags"),
            };
            for name in names {
                let tag = name.as_str().context("expected string tag")?;
                ensure!(rows.insert(tag, None).is_none(), "duplicate {tag}");
            }
        }
    }
    ensure!(!rows.is_empty(), "empty tagged union");
    Ok(rows)
}

fn resolve<'a>(defs: &'a Value, reference: &'a Value) -> Result<(&'a str, &'a Value)> {
    let name = reference
        .as_str()
        .and_then(|r| r.strip_prefix("#/definitions/"))
        .context("expected local reference")?;
    Ok((
        name,
        defs.get(name)
            .with_context(|| format!("unresolved {name}"))?,
    ))
}

fn check_refs(defs: &Value, node: &Value) -> Result<()> {
    match node {
        Value::Object(fields) => {
            if let Some(r) = fields.get("$ref") {
                resolve(defs, r)?;
            }
            for child in fields.values() {
                check_refs(defs, child)?;
            }
        },
        Value::Array(items) => {
            for child in items {
                check_refs(defs, child)?;
            }
        },
        _ => {},
    }
    Ok(())
}

#[derive(Default)]
struct RowNotes {
    reply: Option<String>,
    expanded: Vec<String>,
    sdk: Vec<String>,
}

// Keep the precise schema links beside shapes that can be read offline.
fn row(defs: &Value, tag: &str, body: &Value, reply: Option<&str>) -> Result<String> {
    let mut notes = RowNotes::default();
    let body = if let (Some(model), Some(parts)) = (reply, body.get("allOf")) {
        // replies::restrict adds field or item bounds to the original shape.
        // Neither keyword rejects null. Do not assume that of other overlays.
        let parts = parts.as_array().context("expected reply intersection")?;
        ensure!(
            body.as_object().is_some_and(|o| o.len() == 1)
                && parts.len() == 2
                && parts[1].as_object().is_some_and(|bounds| bounds.len() == 1
                    && (bounds.contains_key("properties") || bounds.contains_key("items"))),
            "unsupported reply intersection for {model}"
        );
        notes.reply = Some(format!(r#"Wire<"{model}">"#));
        &parts[0]
    } else {
        body
    };
    let shape = notation(defs, body, &mut notes)?;
    let mut line = format!("  {tag}: {shape};");
    // A single link to the outer definition covers its nested fields.
    let wire = notes.reply.or_else(|| notes.expanded.into_iter().next());
    let links = wire.into_iter().chain(notes.sdk).collect::<Vec<_>>();
    if !links.is_empty() {
        line.push_str(" // ");
        line.push_str(&links.join(", "));
    }
    line.push('\n');
    Ok(line)
}

fn notation(defs: &Value, body: &Value, notes: &mut RowNotes) -> Result<String> {
    if body == true {
        return Ok("JsonValue".into());
    }
    if let Some(r) = body.get("$ref") {
        let (name, target) = resolve(defs, r)?;
        let wire = format!(r#"Wire<"{name}">"#);
        // These short records lack a matching declaration in the bundled guide.
        // Expand each at most once per row, keeping recursive references finite.
        let picker_result = defs["PickResult"]["properties"]["result"].get("$ref") == Some(r);
        if (picker_result
            || matches!(
                name,
                "PickResult"
                    | "PickRequest"
                    | "SizeInPixels"
                    | "StyledText"
                    | "FocusedPaneInfo"
                    | "DumpSessionLayout"
            ))
            && !notes.expanded.contains(&wire)
        {
            notes.expanded.push(wire);
            return notation(defs, target, notes);
        }
        // Point to differently named SDK examples without substituting reader
        // aliases for the canonical writer (notably RunAction's byte fields).
        let sdk = match name {
            "ClientReply" => Some("SessionSwitchReply"),
            "CommandEntityDef" => Some("EntityDef"),
            "CommandMenuItem" => Some("ContextMenuItem"),
            "Inventory" => Some("SessionInventory"),
            "OpenPaneInNewTabResponse" => Some("PaneInNewTab"),
            "PermissionType" => Some("Permission"),
            "PluginInstanceInfo" => Some("PluginInfo"),
            "RunAction" => Some("Action"),
            "SwitchRequest" => Some("SessionSwitchRequest"),
            _ => None,
        };
        if let Some(alias) = sdk {
            notes.sdk.push(format!("SDK {alias}"));
        }
        return Ok(match name {
            "CompactBytes" => "CompactBytes".into(),
            // When the full reply is linked, use the guide's local record name
            // for the base shape. Its standalone schema lacks the reply bounds.
            "PaneInfo"
            | "TabInfo"
            | "PaneContents"
            | "MultipaneInfo"
            | "ResolvedProject"
            | "AgentProvider"
            | "SessionListSnapshot"
                if notes.reply.is_some() =>
            {
                name.into()
            },
            _ if matches!(
                target["type"].as_str(),
                Some("boolean" | "integer" | "number" | "string")
            ) && target
                .get("enum")
                .is_none_or(|e| e.as_array().is_some_and(|a| a.len() <= 5)) =>
            {
                primitive(target)?
            },
            _ => wire,
        });
    }
    if let Some(parts) = body["allOf"].as_array() {
        ensure!(parts.len() == 1, "unsupported intersection");
        return notation(defs, &parts[0], notes);
    }
    if let Some(parts) = body["anyOf"]
        .as_array()
        .or_else(|| body["oneOf"].as_array())
    {
        ensure!(!parts.is_empty(), "empty union");
        return Ok(parts
            .iter()
            .map(|v| notation(defs, v, notes))
            .collect::<Result<Vec<_>>>()?
            .join(" | "));
    }
    if let Some(types) = body["type"].as_array() {
        ensure!(
            types.len() == 2 && types[1] == "null",
            "unsupported nullable type"
        );
        let mut inner = body.clone();
        inner["type"] = types[0].clone();
        return Ok(format!("{} | null", notation(defs, &inner, notes)?));
    }
    match body["type"].as_str() {
        Some("array") => {
            if let Some(tuple) = body["items"].as_array() {
                ensure!(
                    body["minItems"] == tuple.len() && body["maxItems"] == tuple.len(),
                    "nonfixed tuple"
                );
                let items = tuple
                    .iter()
                    .map(|v| notation(defs, v, notes))
                    .collect::<Result<Vec<_>>>()?;
                return Ok(format!("[{}]", items.join(", ")));
            }
            let item = notation(defs, &body["items"], notes)?;
            Ok(if body["minItems"] == 1 {
                format!("[{item}, ...{item}[]]")
            } else if item.contains(" | ") {
                format!("({item})[]")
            } else {
                format!("{item}[]")
            })
        },
        Some("object") => {
            if let Some(fields) = body["properties"].as_object() {
                ensure!(body["additionalProperties"] == false, "open record");
                let mut entries = Vec::new();
                for (key, value) in fields {
                    let optional = if body["required"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|k| k == key))
                    {
                        ""
                    } else {
                        "?"
                    };
                    entries.push(format!(
                        "{key}{optional}: {}",
                        notation(defs, value, notes)?
                    ));
                }
                return Ok(format!("{{ {} }}", entries.join("; ")));
            }
            let (key, value) = if let Some(patterns) = body["patternProperties"].as_object() {
                ensure!(
                    patterns.len() == 1 && body["propertyNames"].is_object(),
                    "unsupported map"
                );
                (
                    "DecimalKey",
                    patterns.get(r"^\d+$").context("expected decimal keys")?,
                )
            } else {
                let key = match body.get("propertyNames") {
                    None => "string",
                    Some(names)
                        if names["pattern"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("^(?:terminal|plugin)_")) =>
                    {
                        "PaneKey"
                    },
                    _ => bail!("unsupported property names"),
                };
                (key, &body["additionalProperties"])
            };
            Ok(format!("Record<{key}, {}>", notation(defs, value, notes)?))
        },
        _ => primitive(body),
    }
}

fn primitive(body: &Value) -> Result<String> {
    if let Some(value) = body.get("const") {
        return Ok(value.to_string());
    }
    if let Some(values) = body["enum"].as_array() {
        ensure!(!values.is_empty(), "empty enum");
        return Ok(values
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(" | "));
    }
    match body["type"].as_str() {
        Some("integer") => Ok("Integer".into()),
        Some(t @ ("number" | "string" | "boolean" | "null")) => Ok(t.into()),
        _ => bail!("unsupported schema {body}"),
    }
}

pub(crate) fn tables(document: &Value) -> Result<[String; 3]> {
    let defs = &document["definitions"];
    check_refs(defs, document)?;
    let commands = variants(&defs["PluginCommand"]).context("PluginCommand")?;
    let events = variants(&defs["Event"]).context("Event")?;
    let replies = defs["CommandReplies"]["properties"]
        .as_object()
        .context("missing CommandReplies")?;
    ensure!(
        commands
            .keys()
            .copied()
            .eq(replies.keys().map(String::as_str)),
        "command and reply keys differ"
    );

    let mut args = String::from("interface CommandArgs {\n");
    let mut results = String::from("interface CommandReplies {\n");
    for (tag, body) in commands {
        match tag {
            "GetConfigurationRevision" => args.push_str(
                "  /** Returns the current InspectConfiguration revision without the snapshot. */\n",
            ),
            "InspectConfiguration" => args.push_str(
                "  /** Pass a theme name to load its fields; null returns searchable theme names. */\n",
            ),
            "HttpAssets" => args.push_str(
                "  /** Web interface commands for the configured web plugin; see \"Web interface commands\". */\n",
            ),
            "HttpSection" => args.push_str(
                "  /** Adds a section to the builtin web app; see \"Web interface commands\". */\n",
            ),
            _ => {},
        }
        if let Some(body) = body {
            args.push_str(
                &row(defs, tag, body, None).with_context(|| format!("CommandArgs.{tag}"))?,
            );
        } else {
            args.push_str(&format!("  {tag}: undefined;\n"));
        }
        let (model, value) = resolve(defs, &replies[tag]["$ref"])?;
        results.push_str(
            &row(defs, tag, value, Some(model)).with_context(|| format!("CommandReplies.{tag}"))?,
        );
    }
    args.push_str("}\n");
    results.push_str("}\n");
    let mut payloads = String::from("interface EventPayloads {\n");
    let mut units = Vec::new();
    for (tag, body) in events {
        if let Some(body) = body {
            payloads.push_str(
                &row(defs, tag, body, None).with_context(|| format!("EventPayloads.{tag}"))?,
            );
        } else {
            units.push(json!(tag).to_string());
        }
    }
    payloads.push_str(&format!("}}\n\ntype UnitEvent = {};\n", units.join(" | ")));
    Ok([payloads, args, results])
}

pub(super) fn splice(source: &str, tables: &[String; 3]) -> Result<(String, Vec<&'static str>)> {
    let mut result = String::new();
    let mut changed = Vec::new();
    let mut rest = source;
    let mut fence = None;
    for (region, table) in REGIONS.into_iter().zip(tables) {
        let begin = format!("// BEGIN generated {region}\n");
        let end = format!("// END generated {region}\n");
        for marker in [&begin, &end] {
            ensure!(
                source.lines().filter(|l| l.trim() == marker.trim()).count() == 1,
                "missing or duplicate {region} marker"
            );
        }
        let (before, tail) = rest
            .split_once(&begin)
            .with_context(|| format!("missing or reordered {region} start"))?;
        ensure!(before.ends_with('\n'), "invalid {region} start");
        let (old, after) = tail
            .split_once(&end)
            .with_context(|| format!("missing or reordered {region} end"))?;
        ensure!(
            old.ends_with('\n') && !old.contains("```"),
            "invalid {region} end"
        );
        let prefix = &source[..source.len() - tail.len()];
        let fences: Vec<_> = prefix
            .lines()
            .filter(|l| l.trim_start().starts_with("```"))
            .collect();
        ensure!(
            fences.len() % 2 == 1
                && fences.last() == Some(&"```text")
                && *fence.get_or_insert(fences.len()) == fences.len()
                && after.lines().find(|l| l.trim_start().starts_with("```")) == Some("```"),
            "expected {region} in the same text fence"
        );
        // A shifted end marker must never absorb a neighboring definition.
        let mut lines = old.lines();
        let declaration = format!("interface {region} {{");
        ensure!(
            lines.next() == Some(&declaration) && source.matches(&declaration).count() == 1,
            "invalid {region} declaration"
        );
        let close = lines.by_ref().find(|line| !line.starts_with("  "));
        ensure!(close == Some("}"), "invalid {region} closing brace");
        if region == "EventPayloads" {
            ensure!(
                lines.next() == Some("")
                    && lines
                        .next()
                        .is_some_and(|line| line.starts_with("type UnitEvent = "))
                    && source.matches("type UnitEvent = ").count() == 1,
                "invalid UnitEvent"
            );
        }
        ensure!(
            lines.next().is_none(),
            "unexpected text inside {region} markers"
        );
        result.push_str(before);
        result.push_str(&begin);
        result.push_str(table);
        result.push_str(&end);
        if old != table {
            changed.push(region);
        }
        rest = after;
    }
    result.push_str(rest);
    Ok((result, changed))
}
