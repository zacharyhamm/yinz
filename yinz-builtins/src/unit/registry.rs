use super::*;

#[test]
fn registry_lookup_is_exact() {
    for (tag, pane) in [
        ("compact-bar", PanePolicy::Always),
        ("file-finder", PanePolicy::None),
        ("link", PanePolicy::None),
    ] {
        assert_eq!(lookup(tag), Some(&Builtin::steel(tag, pane)));
    }
    for builtin in BUILTINS {
        assert_eq!(lookup(builtin.tag), Some(builtin));
        assert_eq!(
            builtin.destination,
            if builtin.tag == "shared-test" {
                assert_eq!(builtin.pane, PanePolicy::Always);
                Destination::Sdk
            } else if builtin.tag == "repl" {
                Destination::Repl
            } else {
                Destination::Steel
            },
        );
    }
    for invalid in ["", "unknown", "Repl", "yinz:repl", "repl.scm", "../repl"] {
        assert_eq!(lookup(invalid), None, "{invalid:?}");
    }
}
