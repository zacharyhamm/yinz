use crate::{is_compact_command_byte_path, positions::command_field};
use serde_json::json;

pub(super) fn assert_path(path: &str, compact: bool) {
    let segments: Vec<_> = path.split('/').skip(1).map(str::to_owned).collect();
    assert_eq!(is_compact_command_byte_path(&segments), compact, "{path}");
}

#[test]
fn direct_slots_and_recursive_actions_are_exact() {
    for path in [
        "/Write",
        "/FsWrite/contents",
        "/WriteToPaneId/0",
        "/WebRequest/3",
    ] {
        assert_path(path, true);
    }
    for action in [
        "Write/bytes",
        "WriteToPaneId/bytes",
        "PaneNameInput/input",
        "TabNameInput/input",
        "SearchInput/input",
        "RenameTerminalPane/name",
        "RenamePluginPane/name",
        "RenameTab/name",
        "RenamePaneByPaneId/name",
    ] {
        for wrappers in ["", "SkipConfirm/action/SkipConfirm/action/"] {
            assert_path(&format!("/RunAction/0/{wrappers}{action}"), true);
            for root in [
                "/RebindKeys/keys_to_rebind/1/2/0",
                "/RebindKeysGuarded/keys_to_rebind/1/2/0",
                "/RebindKeysGuarded/expected/keybinds/1/1/0/1/0",
                "/SetInputLayer/layer/bindings/1/actions/0",
                "/SetContextMenu/items/1/actions/0",
                "/SetContextMenu/items/1/3/0",
            ] {
                assert_path(&format!("{root}/{wrappers}{action}"), false);
            }
        }
    }
    for path in [
        "",
        "/Write/0",
        "/FsWrite/0",
        "/WebRequest/03",
        "/WebRequest/2",
        "/WriteToPaneId/1",
        "/RunAction/1/Write/bytes",
        "/RunAction/0/SearchInput/bytes",
        "/RunAction/0/SkipConfirm/0/SearchInput/input",
        "/metadata/command/Write",
        "/SetPaneMetadata/2/nested/Blob",
    ] {
        assert_path(path, false);
    }
}

#[test]
fn named_blob_slots_and_legacy_exceptions_are_exact() {
    for (path, compact) in [
        ("/DataDefineEntity/def/attrs/2/default/Blob", true),
        ("/DataDefineEntity/def/attrs/2/6/Blob", false),
        ("/DataDefineEntity/def/2/2/default/Blob", false),
        ("/DataDefineEntity/def/2/2/6/Blob", false),
        ("/DataDefineEntity/def/attrs/2/default/Text", false),
        ("/DataDefineEntity/def/attrs/x/default/Blob", false),
        ("/DataApply/mutations/2/Put/values/1/1/Blob", true),
        ("/DataApply/mutations/2/Update/values/1/1/Blob", true),
        ("/DataApply/mutations/2/Update/values/1/0/Blob", false),
        ("/DataApply/mutations/2/Delete/values/1/1/Blob", false),
        ("/DataApply/mutations/2/Update/filter/In/1/2/Blob", true),
        (
            "/DataApply/mutations/2/Update/filter/Or/0/And/1/Not/In/1/2/Blob",
            true,
        ),
        ("/DataApply/mutations/2/Update/filter/In/0/2/Blob", false),
    ] {
        assert_path(path, compact);
    }
    for comparison in ["Eq", "Ne", "Gt", "Gte", "Lt", "Lte"] {
        for command in ["DataFetch", "DataCount", "DataWatch"] {
            assert_path(
                &format!("/{command}/request/filter/{comparison}/1/Blob"),
                true,
            );
            assert_path(&format!("/{command}/request/2/{comparison}/1/Blob"), false);
            assert_path(&format!("/{command}/request/2/Or/1/Not/In/1/0/Blob"), false);
        }
        for mutation in ["Update", "Delete", "AssertRows"] {
            let root = format!("/DataApply/mutations/2/{mutation}/filter");
            assert_path(&format!("{root}/{comparison}/1/Blob"), mutation != "Update");
            assert_path(&format!("{root}/Not/{comparison}/1/Blob"), true);
        }
    }
}

#[test]
fn malformed_data_apply_does_not_select_or_modify_a_direct_slot() {
    let mut generic = json!({"DataApply": {"mutations": [{"value": {"$yinz-bytes": "AA=="}}]}});
    let original = generic.clone();
    assert!(command_field(&mut generic).is_none());
    assert_eq!(generic, original);
}

#[test]
fn typed_blob_positions_distinguish_legacy_arrays_from_unknown_paths() {
    use crate::positions::{command_blob_position, CommandBlobPosition::*};

    let position = |path: &str| {
        let parts = path
            .split('/')
            .skip(1)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        command_blob_position(&parts)
    };
    for op in ["Eq", "Ne", "Gt", "Gte", "Lt", "Lte"] {
        let root = "/DataApply/mutations/2/Update/filter";
        assert_eq!(position(&format!("{root}/{op}/1/Blob")), Some(LegacyArray));
        assert_eq!(position(&format!("{root}/Not/{op}/1/Blob")), Some(Compact));
        assert_eq!(position(&format!("{root}/{op}/0/Blob")), None);
        assert_eq!(position(&format!("{root}/{op}/01/Blob")), None);
        assert_eq!(position(&format!("{root}/{op}/1/Text")), None);
        assert_eq!(position(&format!("{root}/{op}/1/Blob/0")), None);
    }
    assert_eq!(
        position("/DataApply/mutations/02/Update/filter/In/1/01/Blob"),
        Some(Compact)
    );
    for path in [
        "/DataDefineEntity/def/2/1/default/Blob",
        "/DataDefineEntity/def/attrs/1/6/Blob",
        "/DataFetch/request/2/Eq/1/Blob",
        "/DataApply/mutations/0/Update/1/Eq/1/Blob",
    ] {
        assert_eq!(position(path), None);
    }
}

#[test]
fn event_and_reply_paths_select_only_canonical_output_slots() {
    use crate::{is_event_byte_path, is_reply_byte_path};
    use yinz_types::data::CommandType::*;

    let parts = |path: &str| {
        path.split('/')
            .skip(1)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    for (path, selected) in [
        ("/RunCommandResult/1", true),
        ("/RunCommandResult/2", true),
        ("/RunCommandResult/01", false),
        ("/RunCommandResult/3/Blob", false),
        ("/WebRequestResult/2", true),
        ("/PaneOutput/data", true),
        ("/RunCommandOutput/data", true),
        ("/WebRequestStreamChunk/chunk", true),
        ("/PluginDataChanged/rows/rows/01/2/Blob", true),
        ("/PluginDataChanged/rows/1/0/0/Blob", false),
        ("/PluginDataChanged/rows/rows/0/text/Blob", false),
        ("/UserAction/0/Write/bytes", false),
        ("/ActionComplete/0/Write/bytes", false),
        ("/InitialKeybinds/0/1/0/1/0/Write/bytes", false),
        ("/ModeUpdate/keybinds/0/1/0/1/0/Write/bytes", false),
    ] {
        assert_eq!(is_event_byte_path(&parts(path)), selected, "{path}");
    }
    for (kind, path, selected) in [
        (FsRead, "", true),
        (FsRead, "/0", false),
        (GetPaneGitProbe, "/metadata", true),
        (GetPaneGitProbe, "/config", true),
        (GetPaneGitProbe, "/3", false),
        (GetPaneGitProbe, "/4", false),
        (DataFetch, "/rows/01/2/Blob", true),
        (DataFetch, "/1/0/0/Blob", false),
        (DataWatch, "/rows/rows/0/0/Blob", true),
        (DataWatch, "/1/rows/0/0/Blob", false),
        (DataWatch, "/rows/1/0/0/Blob", false),
        (DataCatalog, "/0/def/attrs/01/default/Blob", true),
        (DataCatalog, "/0/2/2/0/6/Blob", false),
        (DataCatalog, "/0/def/attrs/1/default/Text", false),
        (GetPluginIds, "", false),
    ] {
        assert_eq!(
            is_reply_byte_path(&kind, &parts(path)),
            selected,
            "{kind}/{path}"
        );
    }
}

#[test]
fn has_typed_reply_reports_only_byte_slot_commands() {
    use yinz_types::data::CommandType::*;
    for kind in [FsRead, DataFetch, DataWatch, DataCatalog, GetPaneGitProbe] {
        assert!(crate::has_typed_reply(&kind), "{kind}");
    }
    for kind in [
        GetPluginIds,
        GetTabInfo,
        GetSessionList,
        OpenCommandPaneInNewTab,
        ListClients,
    ] {
        assert!(!crate::has_typed_reply(&kind), "{kind}");
    }
}
