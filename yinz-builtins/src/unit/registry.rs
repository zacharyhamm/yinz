use super::*;

#[test]
fn registry_lookup_is_exact() {
    assert!(lookup("agent-opencode").is_none());
    assert_eq!(BUILTINS.len(), 22);
    let mut tags = std::collections::BTreeSet::new();
    for builtin in BUILTINS {
        assert!(tags.insert(builtin.tag), "duplicate {}", builtin.tag);
        assert_eq!(lookup(builtin.tag), Some(builtin));
        match builtin.tag {
            "agent-exit" | "configuration" | "multiple-select" | "quit-confirmation"
            | "shared-test" | "strider" | "compact-bar" | "tab-bar" | "status-bar" => {
                assert_eq!(builtin.pane, PanePolicy::Always);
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
            | "web"
            | "host-command" => {
                assert_eq!(builtin.pane, PanePolicy::None);
            },
            "new-agent" => {
                let pane = PanePolicy::Unless {
                    key: "duplicate_focused",
                    value: "true",
                };
                assert_eq!(builtin.pane, pane);
            },
            other => panic!("unexpected builtin {other}"),
        };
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
