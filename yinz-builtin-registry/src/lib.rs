//! Supported builtin plugin tags and pane policies.

#![forbid(unsafe_code)]

/// Private first argument for running a registered SDK builtin in a child.
pub const BUILTIN_SDK_RUNNER_ARG: &str = "--builtin-sdk-runner";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PanePolicy {
    None,
    Always,
    Unless {
        key: &'static str,
        value: &'static str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Builtin {
    pub tag: &'static str,
    pub pane: PanePolicy,
}

pub const BUILTINS: &[Builtin] = &[
    Builtin {
        tag: "compact-bar",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "tab-bar",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "status-bar",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "strider",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "configuration",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "file-finder",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "new-agent",
        pane: PanePolicy::Unless {
            key: "duplicate_focused",
            value: "true",
        },
    },
    Builtin {
        tag: "agent-service",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "project-store",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "multiple-select",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "link",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "context-menu",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "agent-policy",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "agent-exit",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "quit-confirmation",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "session-palette",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "layout-palette",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "plugin-palette",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "configuration-palette",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "shared-test",
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "web",
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "host-command",
        pane: PanePolicy::None,
    },
];

pub const BUILTIN_PLUGIN_NAMES: &[&str] = &builtin_names();

const fn builtin_names() -> [&'static str; BUILTINS.len()] {
    let mut names = [""; BUILTINS.len()];
    let mut index = 0;
    while index < BUILTINS.len() {
        names[index] = BUILTINS[index].tag;
        index += 1;
    }
    names
}

pub fn registrations() -> impl Iterator<Item = &'static Builtin> {
    #[cfg(feature = "builtin-sdk-fixture")]
    const FIXTURES: &[Builtin] = &[
        Builtin {
            tag: "test-fixture",
            pane: PanePolicy::Always,
        },
        Builtin {
            tag: "test-fixture-unknown",
            pane: PanePolicy::Always,
        },
        Builtin {
            tag: "test-fixture-conditional",
            pane: PanePolicy::Unless {
                key: "duplicate_focused",
                value: "true",
            },
        },
    ];
    #[cfg(not(feature = "builtin-sdk-fixture"))]
    const FIXTURES: &[Builtin] = &[];
    BUILTINS.iter().chain(FIXTURES)
}

pub fn lookup(tag: &str) -> Option<&'static Builtin> {
    registrations().find(|builtin| builtin.tag == tag)
}
