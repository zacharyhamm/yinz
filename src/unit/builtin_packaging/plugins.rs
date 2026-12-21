use std::collections::BTreeSet;
#[test]
fn registered_builtins_have_sdk_factories() {
    let names = yinz_runtime::consts::BUILTIN_PLUGIN_NAMES;
    let registered: BTreeSet<_> = names.iter().copied().collect();
    assert_eq!(
        registered.len(),
        names.len(),
        "builtin names must be unique"
    );
    assert_eq!(registered.len(), 21);
    for tag in names {
        assert!(
            crate::builtin_sdk_runner::factory(tag.as_ref()).is_some(),
            "{tag}"
        );
    }
}
