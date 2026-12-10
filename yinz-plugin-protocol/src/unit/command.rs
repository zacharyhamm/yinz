use crate::decode_command;
use serde_json::json;
use yinz_types::{data::PluginCommand, input::actions::Action};

#[test]
fn compact_errors_keep_the_existing_precedence() {
    let invalid = json!({"$yinz-bytes":"!"});
    for wire in [
        json!({"Write":invalid,"WriteToPaneId":[[],{"Terminal":5}]}),
        json!({"RunAction":[{"SearchInput":{"input":invalid},"TabNameInput":{"input":[]}},{}]}),
    ] {
        let error = decode_command(wire).unwrap_err();
        assert_eq!(error.to_string(), "decode plugin command");
        assert!(format!("{error:#}").contains("expected map with a single key"));
    }
    let error = decode_command(json!({"WriteToPaneId":[invalid,"bad pane"]})).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "decode command bytes: invalid binary payload base64"
    );
}

#[test]
fn serde_shapes_and_opaque_marker_objects_remain_unchanged() {
    for field in [
        json!({"$yinz-bytes":"!"}),
        json!({"$yinz-bytes":"AA==","extra":true}),
        json!({"$yinz-bytes":7}),
        json!({"wrong":"AA=="}),
        json!([-1]),
        json!([256]),
        json!([1.5]),
        json!(["1"]),
        json!(null),
    ] {
        assert!(decode_command(json!({"Write":field})).is_err(), "{field}");
    }
    let opaque = json!({"nested":[{"$yinz-bytes":"AID/"},{"$yinz-bytes":"!"}]});
    let command = decode_command(json!({"SetPaneMetadata":[{"Terminal":5},"tag",opaque]})).unwrap();
    assert!(
        matches!(command, PluginCommand::SetPaneMetadata(_, key, value)
        if key == "tag" && value == opaque)
    );
    assert_eq!(
        decode_command(json!("GetPluginIds")).unwrap(),
        PluginCommand::GetPluginIds
    );
    assert_eq!(
        decode_command(json!("HideSelf")).unwrap(),
        PluginCommand::HideSelf
    );
    let command = decode_command(json!({"FsWrite":{
        "path":"/data/out","contents":"λ🦀","append":true,"create_dirs":false
    }}))
    .unwrap();
    assert!(
        matches!(command, PluginCommand::FsWrite { path, contents, append: true,
        create_dirs: false } if path == std::path::Path::new("/data/out") && contents == "λ🦀".as_bytes())
    );
}

#[test]
fn bare_compact_run_action_accepts_seventy_wrappers() {
    with_deep_serde_stack(|| {
        let mut action = json!({"SearchInput":{"input":{"$yinz-bytes":"AID/"}}});
        for _ in 0..70 {
            action = json!({"SkipConfirm":{"action":action}});
        }
        let PluginCommand::RunAction(mut action, context) =
            decode_command(json!({"RunAction":[action,{"trace":"deep"}]})).unwrap()
        else {
            panic!("expected RunAction");
        };
        let mut wrappers = 0;
        while let Action::SkipConfirm { action: inner } = action {
            wrappers += 1;
            action = *inner;
        }
        assert_eq!(wrappers, 70);
        assert_eq!(
            action,
            Action::SearchInput {
                input: vec![0, 128, 255]
            }
        );
        assert_eq!(context["trace"], "deep");
    });
}

#[test]
fn timeout_reader_leaves_duration_validation_to_the_service() {
    for seconds in [0.5, -1.0, f64::MAX] {
        let PluginCommand::SetTimeout(timeout) =
            decode_command(json!({"SetTimeout":seconds})).unwrap()
        else {
            panic!("expected SetTimeout");
        };
        assert_eq!(timeout.get(), seconds);
    }
    let error = decode_command(json!({"SetTimeout":null})).unwrap_err();
    assert_eq!(error.to_string(), "decode plugin command");
}

// The baseline serde visitor needs more than libtest's default stack at this
// depth in a debug build. Keep the extra space local to the deep fixtures.
pub(super) fn with_deep_serde_stack(test: impl FnOnce() + Send + 'static) {
    let worker = std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(test)
        .unwrap();
    if let Err(panic) = worker.join() {
        std::panic::resume_unwind(panic);
    }
}
