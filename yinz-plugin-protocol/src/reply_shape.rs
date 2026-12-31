//! Check the named wire grammar after serde has resolved the selected model.
//! The detached input retains structure only, so byte buffers never enter this pass.

use anyhow::{bail, ensure, Result};
use serde_json::{Map, Value};

use crate::ReplyModel;

pub(crate) enum WireShape {
    Null,
    Bool(bool),
    Number { integer_zero: bool },
    String,
    List(Vec<Self>),
    Object(Vec<(String, Self)>),
}

impl WireShape {
    pub(crate) fn of(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(*value),
            Value::Number(value) => Self::Number {
                integer_zero: value.as_u64() == Some(0),
            },
            Value::String(_) => Self::String,
            Value::Array(values) => Self::List(values.iter().map(Self::of).collect()),
            Value::Object(fields) => Self::Object(
                fields
                    .iter()
                    .map(|(key, value)| (key.clone(), Self::of(value)))
                    .collect(),
            ),
        }
    }

    pub(crate) fn check(&self, model: ReplyModel, canonical: &Value) -> Result<()> {
        let mut nonzero_nanos = None;
        self.compare(canonical, Scope::for_reply(model), "$", &mut nonzero_nanos)?;
        if let Some(path) = nonzero_nanos {
            bail!("{path} must be integer zero");
        }
        Ok(())
    }

    fn compare(
        &self,
        canonical: &Value,
        scope: Scope,
        path: &str,
        nonzero_nanos: &mut Option<String>,
    ) -> Result<()> {
        match (self, canonical) {
            (Self::Null, Value::Null)
            | (Self::Bool(_), Value::Bool(_))
            | (Self::String, Value::String(_)) => Ok(()),
            (Self::Number { integer_zero }, Value::Number(_)) => {
                // Duration serde can carry a billion raw nanos into seconds.
                // Report this projection error after the full shape has passed.
                if scope == Scope::Nanos && !integer_zero && nonzero_nanos.is_none() {
                    *nonzero_nanos = Some(path.to_owned());
                }
                Ok(())
            },
            (Self::List(actual), Value::Array(expected)) => {
                ensure!(
                    actual.len() == expected.len(),
                    "{path} has the wrong array length"
                );
                for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
                    actual.compare(
                        expected,
                        scope.element(index),
                        &format!("{path}[{index}]"),
                        nonzero_nanos,
                    )?;
                }
                Ok(())
            },
            (Self::List(actual), Value::Object(expected))
                if !scope.positional_fields().is_empty() =>
            {
                let fields = scope.positional_fields();
                ensure!(
                    actual.len() == fields.len(),
                    "{path} has the wrong positional arity"
                );
                Self::compare_fields(
                    fields.iter().copied().zip(actual),
                    expected,
                    scope,
                    path,
                    nonzero_nanos,
                )
            },
            (Self::Object(actual), Value::Object(expected)) => Self::compare_fields(
                actual.iter().map(|(key, value)| (key.as_str(), value)),
                expected,
                scope,
                path,
                nonzero_nanos,
            ),
            _ => bail!("{path} has the wrong JSON shape"),
        }
    }

    fn compare_fields<'a>(
        actual: impl Iterator<Item = (&'a str, &'a Self)> + Clone,
        expected: &Map<String, Value>,
        scope: Scope,
        path: &str,
        nonzero_nanos: &mut Option<String>,
    ) -> Result<()> {
        for (key, actual) in actual.clone() {
            let field = format!("{path}.{key}");
            match expected.get(key) {
                Some(expected) => {
                    actual.compare(expected, scope.field(key), &field, nonzero_nanos)?
                },
                None if scope == Scope::Pane
                    && matches!(key, "program_status" | "agent_settings") =>
                {
                    let empty = if key == "program_status" {
                        serde_json::json!({"records": [], "current": null})
                    } else {
                        serde_json::json!({"model": null, "effort": null})
                    };
                    actual.compare(&empty, Scope::Plain, &field, nonzero_nanos)?;
                },
                None => ensure!(
                    scope.accepts_omitted_output(key, actual),
                    "{field} is unexpected"
                ),
            }
        }
        // Use the canonical map as a set of required keys, minus the selected
        // reader defaults. The actual map may also contain explicit skipped defaults.
        let mut present = actual
            .map(|(key, _)| key)
            .collect::<std::collections::HashSet<_>>();
        expected.iter().try_for_each(|(key, value)| {
            ensure!(
                present.remove(key.as_str()) || scope.accepts_missing_input(key, value),
                "{path}.{key} is required"
            );
            Ok(())
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Plain,
    PluginIds,
    SessionIncarnation,
    PluginInfo,
    SessionList,
    Session,
    SavedSession,
    Duration,
    Nanos,
    PaneManifest,
    Pane,
    Tab,
    PaneTabs,
    PaneTab,
    PaneTabDescriptor,
    Agent,
    Notification,
    Inventory,
    SessionSwitch,
    TaggedInventory,
    Configuration,
    Patch,
    ProjectSnapshot,
    ProjectConfig,
    Node,
    Provider,
    Launch,
    Restart,
    Input,
    Hook,
    Fetch,
    Watch,
    Entity,
    Definition,
    Attribute,
    Git,
    List(&'static Self),
    Map(&'static Self),
}

impl Scope {
    fn for_reply(model: ReplyModel) -> Self {
        match model {
            ReplyModel::PluginIds => Self::PluginIds,
            ReplyModel::PluginInfo => Self::PluginInfo,
            ReplyModel::SessionList => Self::SessionList,
            ReplyModel::PaneInfo => Self::Pane,
            ReplyModel::TabInfo => Self::Tab,
            ReplyModel::PaneTabs => Self::PaneTabs,
            ReplyModel::Notifications => Self::List(&Self::Notification),
            ReplyModel::Inventory => Self::Inventory,
            ReplyModel::SessionSwitch => Self::SessionSwitch,
            ReplyModel::Configuration => Self::Configuration,
            ReplyModel::ProjectConfig => Self::ProjectSnapshot,
            ReplyModel::AgentProviders => Self::List(&Self::Provider),
            ReplyModel::DataFetch => Self::Fetch,
            ReplyModel::DataWatch => Self::Watch,
            ReplyModel::DataCatalog => Self::List(&Self::Entity),
            ReplyModel::GitProbe => Self::Git,
            _ => Self::Plain,
        }
    }

    fn field(self, key: &str) -> Self {
        use Scope::*;
        match (self, key) {
            (Map(scope), _) => *scope,
            (SessionSwitch, "Inventory") => TaggedInventory,
            (SessionList, "live_sessions") => List(&Session),
            (SessionList, "resurrectable_sessions") => List(&SavedSession),
            (Session, "creation_time") => Duration,
            (Duration, "nanos") => Nanos,
            (Session, "tabs") => List(&Tab),
            (Session, "panes") => PaneManifest,
            (PaneManifest, "panes") => Map(&List(&Pane)),
            (PluginIds, "session_incarnation") => SessionIncarnation,
            (Pane, "agent") => Agent,
            (Pane, "pane_tabs") => PaneTabs,
            (PaneTabs, "tabs") => List(&PaneTab),
            (PaneTab, "descriptor") => PaneTabDescriptor,
            (ProjectSnapshot, "config") => ProjectConfig,
            (ProjectConfig, "sections") => Map(&Node),
            (Configuration, "saved" | "actions") | (Node, "children") => List(&Node),
            (Configuration, "clients" | "action_children" | "templates") => Map(&List(&Node)),
            (Configuration, "overrides") => List(&Patch),
            (Patch, "node") => Node,
            (Provider, "launch") => Launch,
            (Provider, "restart") => Restart,
            (Provider, "input") => Input,
            (Provider, "hooks") => List(&Hook),
            (Watch, "rows") => Fetch,
            (Entity, "def") => Definition,
            (Definition, "attrs") => List(&Attribute),
            _ => Plain,
        }
    }

    fn element(self, index: usize) -> Self {
        match self {
            Self::List(scope) => *scope,
            Self::SavedSession if index == 1 => Self::Duration,
            _ => Self::Plain,
        }
    }

    fn accepts_missing_input(self, field: &str, canonical: &Value) -> bool {
        use Scope::*;
        match (self, field) {
            (PluginIds, "max_session_name_bytes")
            | (PluginInfo, "pane")
            | (Notification, "outcome")
            | (Agent, "detail" | "waiting_on" | "cwd" | "session_id" | "run_id")
            | (Provider, "restart" | "input") => canonical.is_null(),
            (Pane, "metadata") | (ProjectConfig, "sections") | (Node, "properties") => {
                canonical.as_object().is_some_and(serde_json::Map::is_empty)
            },
            (Inventory, "current_server_only")
            | (Patch, "reset")
            | (Agent, "wait_needs_a_person") => canonical.as_bool() == Some(false),
            (Node, "arguments" | "children") | (Provider, "aliases" | "hooks") => {
                canonical.as_array().is_some_and(Vec::is_empty)
            },
            (Agent, "source") => canonical.as_str() == Some("Spawned"),
            // The shared provider structs supply these documented defaults.
            // Keep new fields required until their reader contract is established.
            (Provider, "launch")
            | (Hook, "base" | "executable")
            | (
                Launch,
                "args"
                | "model_args"
                | "prompt_args"
                | "resume_args"
                | "resume_last_args"
                | "resume_before_args"
                | "permissions"
                | "permission_descriptions"
                | "efforts",
            )
            | (
                Restart,
                "values"
                | "switches"
                | "inline_values"
                | "forbidden_commands"
                | "remove_values"
                | "remove_switches"
                | "remove_optional_values"
                | "keep_positionals"
                | "max_positionals",
            )
            | (
                Input,
                "clear_key" | "submit_key" | "submit_delay_ms" | "paste_prefix"
                | "command_prefixes" | "newline",
            ) => true,
            _ => false,
        }
    }

    fn accepts_omitted_output(self, field: &str, actual: &WireShape) -> bool {
        use Scope::*;
        match (self, field, actual) {
            (
                Pane,
                "pane_tabs"
                | "multipane"
                | "display_title"
                | "process_serial"
                | "last_agent_session_id"
                | "last_hook_at_ms",
                WireShape::Null,
            )
            | (Tab, "group" | "incarnation", WireShape::Null)
            | (PluginIds, "session_incarnation", WireShape::Null)
            | (SessionIncarnation, "legacy_session", WireShape::Null)
            | (Agent, "wait_reason", WireShape::Null)
            | (PaneTab, "terminal_id", WireShape::Null)
            | (PaneTabDescriptor, "initial_cwd", WireShape::Null)
            | (PaneTabs, "overlay_group", WireShape::Bool(false))
            | (Input, "reset_command" | "mid_turn", WireShape::Null)
            | (Input, "slash_commands" | "clear_key_mid_turn", WireShape::Bool(false)) => true,
            (Inventory | TaggedInventory, "bookmarks", WireShape::List(items))
            | (Tab, "other_focused_client_slots", WireShape::List(items)) => items.is_empty(),
            (PaneTabDescriptor, "metadata", WireShape::Object(fields)) => fields.is_empty(),
            _ => false,
        }
    }

    fn positional_fields(self) -> &'static [&'static str] {
        match self {
            Self::Fetch => &["columns", "rows", "truncated", "next_cursor"],
            Self::Watch => &["watch_id", "rows"],
            Self::Entity => &["namespace", "owner_plugin", "def"],
            Self::Definition => &["name", "version", "attrs"],
            Self::Attribute => &[
                "name",
                "kind",
                "indexed",
                "full_text",
                "unique",
                "required",
                "default",
            ],
            Self::Git => &["host", "cwd", "exit_code", "metadata", "config"],
            _ => &[],
        }
    }
}
