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
        "/__yinz_runtime/command/Write",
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
