//! Supported builtin tags, their migration destinations and shared UI helpers.

pub mod bar_hints;
pub mod bar_tips;
pub mod common_ui;
pub mod compact_bar;
pub mod file_finder;
pub mod status_render;
pub mod web_actions;

pub mod configuration_drafts;
pub mod configuration_presets;
pub mod opencode;
pub mod project_wizard;
pub mod session_palette;
#[cfg(feature = "web-render")]
pub mod web_render;

/// Private first argument for running a registered SDK builtin in a child.
pub const BUILTIN_SDK_RUNNER_ARG: &str = "--builtin-sdk-runner";

/// Execution destination for a builtin tag.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Destination {
    Steel,
    Sdk { pane: bool },
    Repl,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Builtin {
    pub tag: &'static str,
    pub destination: Destination,
}

impl Builtin {
    const fn steel(tag: &'static str) -> Self {
        Self {
            tag,
            destination: Destination::Steel,
        }
    }
}

pub const BUILTINS: &[Builtin] = &[
    Builtin::steel("compact-bar"),
    Builtin::steel("tab-bar"),
    Builtin::steel("status-bar"),
    Builtin::steel("strider"),
    Builtin::steel("configuration"),
    Builtin::steel("file-finder"),
    Builtin::steel("new-agent"),
    Builtin::steel("agent-service"),
    Builtin::steel("project-store"),
    Builtin::steel("multiple-select"),
    Builtin::steel("link"),
    Builtin::steel("context-menu"),
    Builtin::steel("agent-policy"),
    Builtin::steel("agent-opencode"),
    Builtin::steel("agent-exit"),
    Builtin::steel("quit-confirmation"),
    Builtin::steel("session-palette"),
    Builtin::steel("layout-palette"),
    Builtin::steel("plugin-palette"),
    Builtin::steel("configuration-palette"),
    Builtin::steel("shared-test"),
    Builtin {
        tag: "repl",
        destination: Destination::Repl,
    },
    Builtin::steel("web"),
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
            destination: Destination::Sdk { pane: true },
        },
        Builtin {
            tag: "test-fixture-unknown",
            destination: Destination::Sdk { pane: true },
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
#[path = "unit/registry.rs"]
mod tests;
