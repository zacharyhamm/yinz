use super::*;

#[test]
fn managed_names_are_confined() {
    for name in ["demo", "demo/plugin.kdl", "my-tools/panel"] {
        assert_eq!(validated_name(name).unwrap(), name);
    }
    for name in [
        "",
        "..",
        "./panel",
        "/absolute",
        "-option",
        "a/b/c",
        "a//b",
        "a/../b",
        "has space",
        &"x".repeat(MAX_PLUGIN_NAME_LEN + 1),
    ] {
        assert!(validated_name(name).is_err(), "{name}");
    }
}
