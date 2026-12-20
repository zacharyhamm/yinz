//! Supported builtin tags, their migration destinations and shared UI helpers.

pub mod agent_exit;
pub mod agent_policy;
pub mod bar_hints;
pub mod bar_tips;
pub mod common_ui;
pub mod compact_bar;
pub mod configuration_palette;
pub mod file_finder;
pub mod layout_palette;
pub mod link;
pub mod multiple_select;
pub mod new_agent;
pub mod plugin_palette;
pub mod status_bar;
pub mod status_render;
pub mod strider;
pub mod tab_bar;
pub mod web_actions;

pub mod configuration;
pub mod configuration_drafts;
pub mod configuration_ownership;
pub mod configuration_presets;
pub mod configuration_rebind;
mod configuration_render;
pub mod opencode;
pub mod project_wizard;
pub mod quit_confirmation;
pub mod session_palette;
pub mod shared_test;
#[cfg(feature = "web-render")]
pub mod web;
#[cfg(feature = "web-render")]
pub mod web_render;

/// Private first argument for running a registered SDK builtin in a child.
pub const BUILTIN_SDK_RUNNER_ARG: &str = "--builtin-sdk-runner";

/// Execution destination for a builtin tag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Destination {
    Steel,
    Sdk,
}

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
    pub destination: Destination,
    pub pane: PanePolicy,
}

impl Builtin {
    const fn steel(tag: &'static str, pane: PanePolicy) -> Self {
        Self {
            tag,
            destination: Destination::Steel,
            pane,
        }
    }
}

pub const BUILTINS: &[Builtin] = &[
    Builtin {
        tag: "compact-bar",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "tab-bar",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "status-bar",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "strider",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "configuration",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "file-finder",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "new-agent",
        destination: Destination::Sdk,
        pane: PanePolicy::Unless {
            key: "duplicate_focused",
            value: "true",
        },
    },
    Builtin {
        tag: "agent-service",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "project-store",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "multiple-select",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "link",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "context-menu",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "agent-policy",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin::steel("agent-opencode", PanePolicy::None),
    Builtin {
        tag: "agent-exit",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "quit-confirmation",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "session-palette",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "layout-palette",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "plugin-palette",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "configuration-palette",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
    Builtin {
        tag: "shared-test",
        destination: Destination::Sdk,
        pane: PanePolicy::Always,
    },
    Builtin {
        tag: "web",
        destination: Destination::Sdk,
        pane: PanePolicy::None,
    },
];

/// SDK builtins that ship no installed driver. The disposable plugin-test session has no web
/// listener, so `web` has no publication target there and its load fails; the whole-app web
/// suite covers it.
pub const WITHOUT_INSTALLED_TESTS: &[&str] = &["web"];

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
            destination: Destination::Sdk,
            pane: PanePolicy::Always,
        },
        Builtin {
            tag: "test-fixture-unknown",
            destination: Destination::Sdk,
            pane: PanePolicy::Always,
        },
        Builtin {
            tag: "test-fixture-conditional",
            destination: Destination::Sdk,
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

#[cfg(test)]
#[path = "unit/harness.rs"]
mod harness_tests;
#[cfg(test)]
#[path = "unit/models.rs"]
mod model_tests;
#[cfg(test)]
#[path = "unit/parity.rs"]
mod parity;
#[cfg(test)]
#[path = "unit/shared_test.rs"]
mod shared_test_tests;
#[cfg(test)]
#[path = "unit/registry.rs"]
mod tests;

pub mod context_menu;
