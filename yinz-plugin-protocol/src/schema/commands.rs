//! Specialize only the positions where encode_command differs from serde.
use super::*;

fn payload<'a>(schema: &'a mut Value, tag: &str) -> Result<&'a mut Value> {
    let mut matches = schema["oneOf"]
        .as_array_mut()
        .context("expected external tags")?
        .iter_mut()
        .filter_map(|branch| branch.get_mut("properties")?.get_mut(tag));
    let field = matches.next().with_context(|| format!("missing {tag}"))?;
    ensure!(matches.next().is_none(), "duplicate {tag}");
    Ok(field)
}

fn retarget(schema: &mut Value, path: &str, from: &str, to: &str) -> Result<()> {
    let field = schema
        .pointer_mut(path)
        .with_context(|| format!("missing {from} at {path}"))?;
    ensure!(
        *field == reference(from),
        "expected {from} reference at {path}"
    );
    *field = reference(to);
    Ok(())
}

pub(super) fn project(defs: &mut Value) -> Result<()> {
    let mut action = defs["Action"].clone();
    retarget(
        payload(&mut action, "SkipConfirm")?,
        "/properties/action",
        "Action",
        "RunAction",
    )?;
    let numeric_bytes = payload(&mut action, "Write")?["properties"]["bytes"].clone();
    ensure!(
        numeric_bytes["type"] == "array" && numeric_bytes["items"]["format"] == "uint8",
        "expected Write.bytes to be a byte array"
    );
    for (tag, field) in [
        ("Write", "bytes"),
        ("WriteToPaneId", "bytes"),
        ("PaneNameInput", "input"),
        ("TabNameInput", "input"),
        ("SearchInput", "input"),
        ("RenameTerminalPane", "name"),
        ("RenamePluginPane", "name"),
        ("RenameTab", "name"),
        ("RenamePaneByPaneId", "name"),
    ] {
        let bytes = &mut payload(&mut action, tag)?["properties"][field];
        ensure!(
            *bytes == numeric_bytes,
            "expected byte array in {tag}.{field}"
        );
        *bytes = reference("CompactBytes");
    }
    define(defs, "RunAction", action)?;
    retarget(
        payload(&mut defs["PluginCommand"], "RunAction")?,
        "/items/0",
        "Action",
        "RunAction",
    )?;

    // Menu items skip their actions on events. Only the command writer
    // restores them, and only when there is at least one.
    let mut menu = defs["ContextMenuItem"].clone();
    let fields = menu["properties"].as_object_mut().context("menu fields")?;
    ensure!(
        fields
            .insert(
                "actions".into(),
                json!({"type":"array","minItems":1,"items":reference("Action")})
            )
            .is_none(),
        "event menu contains actions"
    );
    define(defs, "CommandMenuItem", menu)?;
    retarget(
        payload(&mut defs["PluginCommand"], "SetContextMenu")?,
        "/properties/items/items",
        "ContextMenuItem",
        "CommandMenuItem",
    )?;

    let mut data = defs["EventDataValue"].clone();
    let real = payload(&mut data, "Real")?;
    ensure!(real["type"] == json!(["number", "null"]), "unexpected Real");
    real["type"] = json!("number");
    define(defs, "CommandDataValue", data.clone())?;
    let blob = payload(&mut data, "Blob")?;
    ensure!(*blob == reference("CompactBytes"), "unexpected Blob");
    *blob = numeric_bytes;
    define(defs, "UpdateComparisonValue", data)?;

    let mut attr = defs["AttrDef"].clone();
    retarget(
        &mut attr,
        "/properties/default/anyOf/0",
        "EventDataValue",
        "CommandDataValue",
    )?;
    define(defs, "CommandAttrDef", attr)?;
    let mut entity = defs["EntityDef"].clone();
    retarget(
        &mut entity,
        "/properties/attrs/items",
        "AttrDef",
        "CommandAttrDef",
    )?;
    define(defs, "CommandEntityDef", entity)?;
    retarget(
        payload(&mut defs["PluginCommand"], "DataDefineEntity")?,
        "/properties/def",
        "EntityDef",
        "CommandEntityDef",
    )?;

    for tag in ["Put", "Update"] {
        retarget(
            payload(&mut defs["Mutation"], tag)?,
            "/properties/values/items/items/1",
            "EventDataValue",
            "CommandDataValue",
        )?;
    }
    let pred = &mut defs["Pred"];
    const BINARY: [&str; 6] = ["Eq", "Ne", "Gt", "Gte", "Lt", "Lte"];
    for tag in BINARY {
        retarget(
            payload(pred, tag)?,
            "/items/1",
            "EventDataValue",
            "CommandDataValue",
        )?;
    }
    retarget(
        payload(pred, "In")?,
        "/items/1/items",
        "EventDataValue",
        "CommandDataValue",
    )?;

    // Only direct binary comparisons in Update.filter retain byte arrays.
    // In and every recursive edge still use the ordinary command projection.
    let mut update = pred.clone();
    for tag in BINARY {
        retarget(
            payload(&mut update, tag)?,
            "/items/1",
            "CommandDataValue",
            "UpdateComparisonValue",
        )?;
    }
    define(defs, "UpdateFilter", update)?;
    retarget(
        payload(&mut defs["Mutation"], "Update")?,
        "/properties/filter",
        "Pred",
        "UpdateFilter",
    )
}
