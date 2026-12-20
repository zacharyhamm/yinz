use super::*;

#[test]
fn registry_lookup_is_exact() {
    for (tag, pane) in [
        ("compact-bar", PanePolicy::Always),
        ("agent-opencode", PanePolicy::None),
    ] {
        assert_eq!(lookup(tag), Some(&Builtin::steel(tag, pane)));
    }
    for builtin in BUILTINS {
        assert_eq!(lookup(builtin.tag), Some(builtin));
        let expected = match builtin.tag {
            "agent-exit" | "configuration" | "multiple-select" | "quit-confirmation"
            | "shared-test" | "strider" | "tab-bar" | "status-bar" => {
                assert_eq!(builtin.pane, PanePolicy::Always);
                Destination::Sdk
            },
            "context-menu"
            | "agent-policy"
            | "layout-palette"
            | "plugin-palette"
            | "link"
            | "file-finder"
            | "agent-service"
            | "project-store"
            | "session-palette"
            | "configuration-palette"
            | "web" => {
                assert_eq!(builtin.pane, PanePolicy::None);
                Destination::Sdk
            },
            "new-agent" => {
                let pane = PanePolicy::Unless {
                    key: "duplicate_focused",
                    value: "true",
                };
                assert_eq!(builtin.pane, pane);
                Destination::Sdk
            },
            _ => Destination::Steel,
        };
        assert_eq!(builtin.destination, expected);
    }
    for invalid in [
        "",
        "unknown",
        "Link",
        "yinz:link",
        "link.scm",
        "../link",
        "repl",
    ] {
        assert_eq!(lookup(invalid), None, "{invalid:?}");
    }
}
