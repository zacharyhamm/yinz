//! Display-only plugin palette protocol. Callbacks never cross this boundary.
use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::data::PaneId;

pub const MAX_DISPLAY_BYTES: usize = 256 * 1024;

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteScope"))]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Scope {
    pub registration: String,
    pub opening: u64,
    pub view: u64,
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    pub client_id: u32,
    pub pane_id: PaneId,
    pub tab_id: u64,
    pub current_project: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<ActionViewport>,
}

/// Provider-local action IDs in the visible nested source view.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionViewport {
    pub visible_ids: Vec<String>,
    /// The row that replacement rows must keep, or none if the highlight may move.
    pub selected_id: Option<String>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteAction"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub cells: Option<Vec<String>>,
    /// The row reports a state and is not a destination. Choosing it shows its text.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub status: bool,
    /// An error from this provider that the row's reply makes out of date.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub resolves: Option<ResolvedError>,
}

/// The palette removes `error` if it still shows exactly this text.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteResolvedError"))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedError {
    pub error: String,
    /// The error to show instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub replacement: Option<String>,
}

/// Ordered table column. Width is a preferred terminal-cell width; omission fills
/// remaining space. At most one column may omit width. A table with rows leaves out the
/// columns that have no text in any of them.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteColumn"))]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Column {
    pub header: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(required))]
    pub width: Option<usize>,
    #[serde(default = "one")]
    pub max_lines: usize,
    /// The column explains the row. A narrow palette can leave it out of the table and show
    /// the highlighted row's text below the rows. Set it on the last column only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub explains: bool,
}

impl Default for Column {
    fn default() -> Self {
        Self {
            header: String::new(),
            width: None,
            max_lines: one(),
            explains: false,
        }
    }
}

fn one() -> usize {
    1
}

/// Also used for source refreshes, whose replies carry actions alone.
pub fn validate_table(columns: &[Column], actions: &[Action]) -> Result<(), String> {
    if columns.len() > 16 || columns.iter().filter(|c| c.width.is_none()).count() > 1 {
        return Err("Palette tables allow up to 16 columns and one flexible column".into());
    }
    for column in columns {
        label(&column.header)?;
        if !(1..=3).contains(&column.max_lines)
            || column.width.is_some_and(|w| !(1..=512).contains(&w))
        {
            return Err("Palette column widths must be 1..512 and maxLines 1..3".into());
        }
    }
    for action in actions {
        if let Some(cells) = &action.cells
            && (columns.is_empty() || cells.len() != columns.len())
        {
            return Err("Palette cells must match the view columns".into());
        }
    }
    Ok(())
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteInputOptions"))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputOptions {
    pub kind: String,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub minimum: Option<i64>,
    #[serde(default)]
    pub maximum: Option<i64>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteField"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Field {
    Input {
        id: String,
        label: String,
        #[serde(default, rename = "initialValue")]
        initial_value: String,
        options: InputOptions,
    },
    Text {
        id: String,
        label: String,
        #[serde(default, rename = "initialValue")]
        initial_value: String,
    },
    Directory {
        id: String,
        label: String,
        #[serde(default, rename = "initialValue")]
        initial_value: String,
    },
    Choice {
        id: String,
        label: String,
        options: Vec<String>,
        #[serde(default, rename = "initialValue")]
        initial_value: Option<String>,
    },
}

impl Field {
    pub fn id(&self) -> &str {
        match self {
            Self::Input { id, .. }
            | Self::Text { id, .. }
            | Self::Directory { id, .. }
            | Self::Choice { id, .. } => id,
        }
    }

    /// Validate one field. The enclosing reply checks uniqueness and size limits.
    pub fn validate(&self) -> Result<(), String> {
        label(self.id())?;
        self.validate_contents()
    }

    fn validate_contents(&self) -> Result<(), String> {
        match self {
            Self::Input {
                label: name,
                initial_value,
                options,
                ..
            } => {
                label(name)?;
                plain_text(initial_value)?;
                plain_text(&options.help)?;
                plain_text(&options.error)?;
                if !["text", "number", "multiline", "file", "directory", "key"]
                    .contains(&options.kind.as_str())
                {
                    return Err("Unknown palette input kind".into());
                }
                if options
                    .minimum
                    .zip(options.maximum)
                    .is_some_and(|(min, max)| min > max)
                {
                    return Err("Invalid number bounds".into());
                }
            },
            Self::Directory {
                label: name,
                initial_value,
                ..
            }
            | Self::Text {
                label: name,
                initial_value,
                ..
            } => {
                label(name)?;
                plain_text(initial_value)?;
            },
            Self::Choice {
                label: name,
                options,
                initial_value,
                ..
            } => {
                label(name)?;
                if options.is_empty()
                    || initial_value.as_ref().is_some_and(|v| !options.contains(v))
                {
                    return Err("Palette choices require options and a valid default".into());
                }
                for option in options {
                    label(option)?;
                }
            },
        }
        Ok(())
    }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteView"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum View {
    Actions {
        title: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        #[cfg_attr(feature = "schema", schemars(extend("minLength" = 1)))]
        description: String,
        actions: Vec<Action>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[cfg_attr(feature = "schema", schemars(extend("minItems" = 1)))]
        columns: Vec<Column>,
        source: Option<String>,
        #[serde(default, rename = "initialQuery")]
        initial_query: String,
    },
    Form {
        title: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        #[cfg_attr(feature = "schema", schemars(extend("minLength" = 1)))]
        description: String,
        fields: Vec<Field>,
        #[serde(rename = "submitLabel")]
        submit_label: String,
        handle: String,
        #[serde(default)]
        actions: Vec<Action>,
        #[serde(default)]
        confirmation: bool,
    },
    Text {
        title: String,
        text: String,
    },
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteReply"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Reply {
    Fields {
        values: BTreeMap<String, String>,
    },
    Actions {
        actions: Vec<Action>,
    },
    View {
        view: View,
    },
    Complete {
        notification: String,
        view: Option<View>,
    },
    /// Go back to the open view `to`, which keeps its search and selection and refreshes.
    /// Pages above it close. `view` then opens on top of it. The palette closes if `to` is no
    /// longer open and there is no `view`.
    Return {
        to: u64,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        #[cfg_attr(feature = "schema", schemars(extend("minLength" = 1)))]
        notification: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "schema", schemars(required))]
        view: Option<View>,
    },
    Close,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "PaletteCommand"))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum Command {
    Suspend {
        scope: Scope,
        suspended: bool,
    },
    Register {
        id: String,
        title: String,
        registration: String,
        #[serde(default, rename = "staticActions")]
        static_actions: bool,
    },
    Unregister {
        registration: String,
    },
    Reply {
        scope: Scope,
        result: Result<Reply, String>,
    },
    Close {
        scope: Scope,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Message {
    Discover {
        scope: Scope,
        context: Context,
        query: String,
        source: Option<String>,
    },
    Execute {
        scope: Scope,
        context: Context,
        handle: String,
        values: Option<BTreeMap<String, String>>,
    },
    Cancel {
        scope: Scope,
    },
    Release {
        handles: Vec<String>,
    },
    Dismiss {
        opening: u64,
    },
    Disconnect,
}

impl TryFrom<serde_json::Value> for Message {
    type Error = serde_json::Error;

    fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
        serde_json::from_value(value)
    }
}

pub fn label(value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        Err("Palette labels and IDs must be nonempty text without controls".into())
    } else {
        Ok(())
    }
}

pub fn plain_text(value: &str) -> Result<(), String> {
    if value
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        Err("Palette text must not contain terminal controls".into())
    } else {
        Ok(())
    }
}

pub fn validate_actions(actions: &[Action]) -> Result<(), String> {
    if actions.len() > 100 {
        return Err("Palette replies are limited to 100 actions".into());
    }
    let mut ids = HashSet::new();
    for action in actions {
        label(&action.id)?;
        label(&action.label)?;
        label(&action.handle)?;
        plain_text(&action.description)?;
        if let Some(resolved) = &action.resolves {
            plain_text(&resolved.error)?;
            plain_text(resolved.replacement.as_deref().unwrap_or_default())?;
        }
        if let Some(cells) = &action.cells {
            if cells.is_empty() || cells.len() > 16 {
                return Err("Palette actions allow 1..16 cells".into());
            }
            for cell in cells {
                plain_text(cell)?;
            }
        }
        for alias in &action.aliases {
            label(alias)?;
        }
        if !ids.insert(&action.id) {
            return Err("Palette action IDs must be unique".into());
        }
    }
    Ok(())
}

impl Reply {
    pub fn validate(&self) -> Result<(), String> {
        if serde_json::to_vec(self).map_err(|e| e.to_string())?.len() > MAX_DISPLAY_BYTES {
            return Err("Palette display data exceeds 256 KiB".into());
        }
        match self {
            Self::Fields { values } => {
                for (id, value) in values {
                    label(id)?;
                    plain_text(value)?;
                }
                Ok(())
            },
            Self::Actions { actions } => validate_actions(actions),
            Self::Close => Ok(()),
            Self::Complete { notification, view } => {
                label(notification)?;
                if let Some(view) = view {
                    Self::View { view: view.clone() }.validate()?;
                }
                Ok(())
            },
            Self::Return {
                notification, view, ..
            } => {
                if !notification.is_empty() {
                    label(notification)?;
                }
                if let Some(view) = view {
                    Self::View { view: view.clone() }.validate()?;
                }
                Ok(())
            },
            Self::View { view } => match view {
                View::Actions {
                    title,
                    description,
                    actions,
                    source,
                    initial_query,
                    columns,
                } => {
                    validate_table(columns, actions)?;
                    plain_text(description)?;
                    plain_text(initial_query)?;
                    label(title)?;
                    if let Some(source) = source {
                        label(source)?;
                    }
                    validate_actions(actions)
                },
                View::Text { title, text } => {
                    label(title)?;
                    plain_text(text)
                },
                View::Form {
                    title,
                    description,
                    fields,
                    submit_label,
                    handle,
                    actions,
                    ..
                } => {
                    label(title)?;
                    plain_text(description)?;
                    label(submit_label)?;
                    label(handle)?;
                    validate_actions(actions)?;
                    validate_table(&[], actions)?;
                    if fields.len() > 16 {
                        return Err("Palette forms are limited to 16 fields".into());
                    }
                    let mut ids = HashSet::new();
                    for field in fields {
                        label(field.id())?;
                        if !ids.insert(field.id()) {
                            return Err("Palette field IDs must be unique".into());
                        }
                        field.validate_contents()?;
                    }
                    Ok(())
                },
            },
        }
    }

    pub fn handles(&self) -> Vec<String> {
        match self {
            Self::Complete {
                view: Some(view), ..
            }
            | Self::Return {
                view: Some(view), ..
            } => Self::View { view: view.clone() }.handles(),
            Self::Actions { actions } => actions.iter().map(|a| a.handle.clone()).collect(),
            Self::View {
                view: View::Actions {
                    actions, source, ..
                },
            } => actions
                .iter()
                .map(|a| a.handle.clone())
                .chain(source.iter().cloned())
                .collect(),
            Self::View {
                view: View::Form {
                    handle, actions, ..
                },
            } => std::iter::once(handle.clone())
                .chain(actions.iter().map(|a| a.handle.clone()))
                .collect(),
            _ => vec![],
        }
    }
}

#[cfg(test)]
#[path = "unit/command_palette.rs"]
mod tests;
