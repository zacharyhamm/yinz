//! Configuration snapshots and guided edits shared by plugin runtimes.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Bare success reply for `InspectConfiguration` and `EditConfiguration`.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigurationSnapshot {
    pub revision: String,
    pub catalog: Vec<ConfigurationSetting>,
    pub saved: Vec<Node>,
    /// Effective nodes keyed by the client's ID as a string.
    pub clients: BTreeMap<String, Vec<Node>>,
    pub overrides: Vec<Patch>,
    pub notice: String,
    pub actions: Vec<Node>,
    pub action_properties: BTreeMap<String, BTreeMap<String, ActionPropertyValue>>,
    pub action_children: BTreeMap<String, Vec<Node>>,
    pub sections: Vec<String>,
    pub section_timing: BTreeMap<String, String>,
    /// Node templates keyed by path patterns such as `keybinds/*`.
    pub templates: BTreeMap<String, Vec<Node>>,
    /// Paths that earlier permanent edits set or removed. A reset gives up only these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed: Vec<Vec<String>>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConfigurationSetting {
    pub name: String,
    pub label: String,
    pub kind: String,
    pub choices: Vec<String>,
    pub minimum: Option<u64>,
    pub maximum: Option<u64>,
    pub help: String,
    /// One of the constants in [`timing`].
    pub timing: String,
    /// Where the value is stored, when that is not a top-level entry called `name`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<String>,
    /// What applies without a configured value, as text for users: `Enabled`, `12 points`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default: String,
    /// The group that lists this setting, such as `Appearance`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    /// Inclusive limits of a `decimal` or `integer` setting. These can be negative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub range: Option<[f64; 2]>,
}

impl ConfigurationSetting {
    pub fn full_path(&self) -> Vec<String> {
        if self.path.is_empty() {
            vec![self.name.clone()]
        } else {
            self.path.clone()
        }
    }

    /// Whether the value can only be saved, because a running session does not read it.
    pub fn permanent_only(&self) -> bool {
        timing::permanent_only(&self.timing)
    }
}

/// The groups of the configuration palette in display order, each with what it holds. The
/// descriptions fit one table line.
pub const CATEGORIES: [(&str, &str); 15] = [
    (APPEARANCE, "Theme, frames, animations and screensaver"),
    (KEYBOARD, "Key bindings, input modes and key protocol"),
    (MOUSE, "Clicks, hover, focus and the context menu"),
    (PANES, "Tab groups, layout, stacking and scrollback"),
    (CLIPBOARD, "Copying, selecting text and links"),
    (NOTIFICATIONS, "Position, timing, bell and desktop alerts"),
    (SHELL, "Shell, folders, layouts and variables"),
    (SESSIONS, "Starting, detaching, saving and restoring"),
    (AGENTS, "Agent panes, colors and summaries"),
    (PLUGINS, "Plugin list, hooks, runners and options"),
    (WINDOW_TEXT, "Font, size and spacing in Yinz windows"),
    (WINDOW_LOOK, "Padding, transparency, cursor and buttons"),
    (WINDOW_BEHAVIOR, "Startup size, fullscreen, scroll, remote"),
    (WEB, "Use your agents from a browser or phone"),
    (OTHER, "Settings kept for compatibility"),
];
pub const APPEARANCE: &str = "Appearance";
pub const KEYBOARD: &str = "Keyboard";
pub const MOUSE: &str = "Mouse";
pub const PANES: &str = "Panes and tabs";
pub const CLIPBOARD: &str = "Copy and links";
pub const NOTIFICATIONS: &str = "Notifications";
pub const SHELL: &str = "Shell and environment";
pub const SESSIONS: &str = "Sessions";
pub const AGENTS: &str = "Agents";
pub const PLUGINS: &str = "Plugins";
pub const WINDOW_TEXT: &str = "Window text";
pub const WINDOW_LOOK: &str = "Window look";
pub const WINDOW_BEHAVIOR: &str = "Window behavior";
pub const WEB: &str = "Web access";
pub const OTHER: &str = "Other";

/// Part of a [`ConfigurationSnapshot::notice`]. A plugin can be installed later, so a file that is
/// not there does not refuse the edit. The configuration palette looks for this text and repeats it.
pub const MISSING_PLUGIN: &str = "This plugin file does not exist yet";

/// When a changed value takes effect. Both sides of the editor compare these exact texts.
pub mod timing {
    pub const SESSION: &str = "Applies to this session";
    pub const NEW_PANES: &str = "Applies to new panes";
    pub const NEW_PLUGINS: &str = "Applies to new plugin instances";
    pub const NEXT_SESSION: &str = "On next session start";
    pub const NEXT_CLIENT: &str = "On next client start";
    /// Native windows read the saved files only.
    pub const OPEN_WINDOWS: &str = "Open windows update after saving";
    pub const NEW_WINDOWS: &str = "Applies to new windows after saving";
    /// Commands outside a session read the setting each time.
    pub const COMMANDS: &str = "Applies to later commands after saving";
    pub const OPEN_OVERLAYS: &str = "Applies when you open the overlay again";
    /// Runner definitions belong to the session, so no client can override them.
    pub const RUNNERS: &str = "Applies to plugins started after saving";

    pub fn permanent_only(timing: &str) -> bool {
        [
            NEXT_SESSION,
            NEXT_CLIENT,
            OPEN_WINDOWS,
            NEW_WINDOWS,
            COMMANDS,
            RUNNERS,
        ]
        .contains(&timing)
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ActionPropertyValue {
    String(String),
    Number(serde_json::Number),
    Bool(bool),
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    #[serde(default)]
    pub arguments: Vec<serde_json::Value>,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub children: Vec<Node>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    #[serde(default)]
    pub reset: bool,
    pub path: Vec<String>,
    pub node: Option<Node>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "ConfigurationDestination"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    Session,
    Permanent,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "ConfigurationEdit"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub revision: String,
    pub destination: Destination,
    pub patches: Vec<Patch>,
    #[serde(default)]
    pub reset: Vec<Vec<String>>,
    /// Reply with the configuration this edit would produce, without applying it. The
    /// reply keeps the submitted revision and an empty notice.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preview: bool,
}
