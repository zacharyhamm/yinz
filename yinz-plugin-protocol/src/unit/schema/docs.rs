use super::*;

#[test]
fn rows_follow_schema_and_reject_unknown_shapes() {
    let mut doc = schema::document().unwrap();
    let tables = schema::docs::tables(&doc).unwrap();
    for (table, row) in [
        (0, "Timer: number | null;"),
        (0, "ProjectProvidersChanged: Wire<\"ProjectProvider\">[];"),
        (
            0,
            r#"PickResult: { request_id: string; result: { Ok: string | null } | { Err: string } }; // Wire<"PickResult">"#,
        ),
        (
            0,
            "CellPixelSizeChanged: { height: Integer; width: Integer } | null;",
        ),
        (
            1,
            "FsRead: { max_bytes: Integer | null; offset: Integer | null; path: string };",
        ),
        (
            1,
            "SetProjectContext: [string[], [Wire<\"PaneId\">, string][], Record<string, string>];",
        ),
        (1, "GetClientTimezone: { client_id?: Integer };"),
        (1, "SetTabProjects: Record<DecimalKey, string>;"),
        (1, "GetPluginIds: undefined;"),
        (
            1,
            r#"RequestPluginPermissions: Wire<"PermissionType">[]; // SDK Permission"#,
        ),
        (2, "FsRead: CompactBytes;"),
        (
            2,
            r#"GetPaneInfo: PaneInfo | null; // Wire<"ReplyPaneInfo">"#,
        ),
        (2, r#"GetTabInfo: TabInfo | null; // Wire<"ReplyTabInfo">"#),
        (
            2,
            r#"GetPaneScrollback: PaneContents | null; // Wire<"ReplyScrollback">"#,
        ),
        (
            2,
            r#"GetSessionInventory: Wire<"Inventory">; // SDK SessionInventory"#,
        ),
        (
            2,
            r#"Pick: { cwd: string; options: Wire<"PickOptions"> } | null; // Wire<"ReplyPick">"#,
        ),
        (
            2,
            r#"UpdateMultipane: MultipaneInfo; // Wire<"ReplyMultipane">"#,
        ),
        (2, "Write: null;"),
        (2, "OpenFile: { Terminal: Integer } | null;"),
        (2, "RestartAgentPane: { command: [string, ...string[]];"),
    ] {
        assert!(tables[table].contains(row), "{row}");
    }
    for alias in tables
        .iter()
        .flat_map(|table| table.lines())
        .filter_map(|line| line.split_once("// SDK ").map(|(_, name)| name))
    {
        assert!(
            GUIDE.contains(&format!("interface {alias} {{"))
                || GUIDE.contains(&format!("type {alias} =")),
            "missing bundled SDK declaration for {alias}"
        );
    }
    let path = doc["definitions"]["PluginCommand"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .position(|v| v["properties"].get("FsRead").is_some())
        .unwrap();
    for shape in [
        json!({"type":"boolean"}),
        json!({"$ref":"#/definitions/Missing"}),
        json!({"mystery":42}),
    ] {
        doc["definitions"]["PluginCommand"]["oneOf"][path]["properties"]["FsRead"]["properties"]
            ["offset"] = shape.clone();
        let result = schema::docs::tables(&doc);
        if shape["type"] == "boolean" {
            assert!(result.unwrap()[1].contains("offset: boolean;"));
        } else {
            assert!(result.is_err());
        }
    }
}

#[test]
fn bundled_shapes_follow_references_and_reply_bounds() {
    let mut doc = schema::document().unwrap();
    let defs = &mut doc["definitions"];
    defs["Result_of_Nullable_string_or_string"]["oneOf"][0]["properties"]["Ok"] =
        json!({"type":"boolean"});
    let base = &mut defs["ReplyPaneInfo"]["allOf"][0];
    *base = base["anyOf"][0].take();
    let [events, _, replies] = schema::docs::tables(&doc).unwrap();
    assert!(events.contains("result: { Ok: boolean } | { Err: string }"));
    assert!(replies.contains(r#"GetPaneInfo: PaneInfo; // Wire<"ReplyPaneInfo">"#));

    // A type constraint can remove null, unlike the supported field bounds.
    doc["definitions"]["ReplyTabInfo"]["allOf"][1]["type"] = json!("object");
    let error = schema::docs::tables(&doc).unwrap_err();
    assert!(error.to_string().contains("CommandReplies.GetTabInfo"));
}

#[test]
fn failed_guide_write_preserves_handwritten_prose() {
    use std::io::{self, Write};

    let tmp = tempfile::tempdir().unwrap();
    let guide = tmp.path().join("guide.md");
    let updated = format!("{GUIDE}\nHandwritten note after the generated tables.\n");
    let original = updated.replacen("Timer: number | null;", "Timer: number;", 1);
    assert_ne!(original, updated);
    fs::write(&guide, &original).unwrap();

    let error = schema::replace_guide(&guide, |file| {
        file.write_all(&updated.as_bytes()[..updated.len() / 2])?;
        Err(io::ErrorKind::FileTooLarge.into())
    })
    .unwrap_err();
    assert_eq!(
        error.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::FileTooLarge
    );
    assert_eq!(fs::read_to_string(&guide).unwrap(), original);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
}

#[test]
fn guide_replacement_preserves_permissions_and_respects_existing_files() {
    let tmp = tempfile::tempdir().unwrap();
    let guide = tmp.path().join("guide.md");
    let path = tmp.path().join("schema.json");
    let stale = GUIDE.replacen("Timer: number | null;", "Timer: number;", 1);
    fs::write(&guide, &stale).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&guide, fs::Permissions::from_mode(0o640)).unwrap();
    }
    let permissions = fs::metadata(&guide).unwrap().permissions();
    let occupied = guide.with_added_extension(format!("{}.tmp", std::process::id()));
    fs::write(&occupied, "unrelated").unwrap();
    let error = schema::update(&path, &guide, false).unwrap_err();
    assert!(error.to_string().contains("guide.md"));
    assert_eq!(fs::read_to_string(&occupied).unwrap(), "unrelated");
    assert_eq!(fs::read_to_string(&guide).unwrap(), stale);

    fs::remove_file(occupied).unwrap();
    schema::update(&path, &guide, false).unwrap();
    assert_eq!(fs::read_to_string(&guide).unwrap(), GUIDE);
    assert_eq!(fs::metadata(&guide).unwrap().permissions(), permissions);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 2);
}

#[test]
fn table_drift_and_damaged_markers_are_read_only() {
    let tmp = tempfile::tempdir().unwrap();
    let guide = tmp.path().join("guide.md");
    let path = tmp.path().join("schema.json");
    let error = |check| format!("{:#}", schema::update(&path, &guide, check).unwrap_err());
    for check in [true, false] {
        assert!(error(check).contains("restore"));
        assert!(!path.exists() && !guide.exists());
    }
    let original = format!(
        "before\n{}after\n",
        GUIDE.replace(
            "interface PipeMessage",
            "// sentinel\ninterface PipeMessage"
        )
    );
    fs::write(&guide, &original).unwrap();
    schema::update(&path, &guide, false).unwrap();
    let bytes = fs::read(&path).unwrap();
    for (region, needle) in [
        ("EventPayloads", "Timer: number"),
        ("EventPayloads", "\"BeforeClose\" |"),
        ("CommandArgs", "offset: Integer | null; path:"),
        ("CommandReplies", "FsRead: CompactBytes"),
    ] {
        let stale = original.replacen(needle, "obsolete", 1);
        assert_ne!(stale, original);
        fs::write(&guide, &stale).unwrap();
        let diagnostic = error(true);
        assert!(
            diagnostic.contains(region)
                && diagnostic.contains("guide.md")
                && diagnostic.contains("cargo x plugin-schema"),
            "{diagnostic}"
        );
        assert_eq!(fs::read_to_string(&guide).unwrap(), stale);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        fs::write(&path, "old").unwrap();
        assert!(error(true).contains("schema.json"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        for _ in 0..2 {
            schema::update(&path, &guide, false).unwrap();
            assert_eq!(fs::read_to_string(&guide).unwrap(), original);
            assert_eq!(fs::read(&path).unwrap(), bytes);
            schema::update(&path, &guide, true).unwrap();
        }
    }
    let marker = "// BEGIN generated CommandArgs";
    for damaged in [
        original.replace(marker, ""),
        original.replace(
            "// END generated CommandReplies",
            "type Keep = string;\n// END generated CommandReplies",
        ),
        original.replace(
            "}\n// END generated CommandArgs",
            "// END generated CommandArgs",
        ),
        original.replace(marker, &format!("{marker}\n{marker}")),
        original.replace(marker, "// END generated CommandArgs"),
        original
            .replace("CommandArgs", "tmp")
            .replace("CommandReplies", "CommandArgs")
            .replace("tmp", "CommandReplies"),
        original.replacen("```text", "```rust", 1),
        original.replace(
            "interface CommandArgs {",
            "interface CommandArgs {\ninterface CommandArgs {",
        ),
    ] {
        fs::write(&guide, &damaged).unwrap();
        fs::write(&path, "old").unwrap();
        for check in [true, false] {
            assert!(error(check).contains("restore"));
            assert_eq!(fs::read_to_string(&guide).unwrap(), damaged);
            assert_eq!(fs::read_to_string(&path).unwrap(), "old");
        }
    }
}
