//! Managed command palette [providers](register), typed deliveries, fields and display text.
pub use crate::types::{
    command_palette::*,
    text::{escape_literal, sanitize},
};
use crate::{Host, Json};
mod provider;
pub use provider::*;
pub(crate) use provider::{dispatch, Invocation, Registry};

/// Decode one bare delivery, logging a single diagnostic on malformed input.
pub fn decode(message: Json, host: &mut Host<'_>) -> Option<Message> {
    match Message::try_from(message) {
        Ok(message) => Some(message),
        Err(_) => {
            host.log("Malformed command palette message");
            None
        },
    }
}

/// Settings for non-choice fields. Even an empty help or error string selects
/// an Input for text and directory fields. Only Input carries bounds.
#[derive(Default)]
pub struct Input {
    pub initial_value: String,
    pub help: Option<String>,
    pub error: Option<String>,
    pub minimum: Option<i64>,
    pub maximum: Option<i64>,
}

fn checked(field: Field) -> Result<Field, String> {
    field.validate()?;
    Ok(field)
}

fn input(kind: &str, id: &str, label: &str, settings: Input) -> Result<Field, String> {
    let id = id.into();
    let label = label.into();
    let Input {
        initial_value,
        help,
        error,
        minimum,
        maximum,
    } = settings;
    checked(match (kind, help, error) {
        ("text", None, None) => Field::Text {
            id,
            label,
            initial_value,
        },
        ("directory", None, None) => Field::Directory {
            id,
            label,
            initial_value,
        },
        (_, help, error) => Field::Input {
            id,
            label,
            initial_value,
            options: InputOptions {
                kind: kind.into(),
                help: help.unwrap_or_default(),
                error: error.unwrap_or_default(),
                minimum,
                maximum,
            },
        },
    })
}

pub fn text(id: &str, label: &str, settings: Input) -> Result<Field, String> {
    input("text", id, label, settings)
}

/// Directory text entry. Managed forms add Browse automatically.
pub fn directory(id: &str, label: &str, settings: Input) -> Result<Field, String> {
    input("directory", id, label, settings)
}

pub fn multiline(id: &str, label: &str, settings: Input) -> Result<Field, String> {
    input("multiline", id, label, settings)
}

pub fn number(id: &str, label: &str, settings: Input) -> Result<Field, String> {
    input("number", id, label, settings)
}

/// File path text entry. Managed forms add Browse automatically.
pub fn file(id: &str, label: &str, settings: Input) -> Result<Field, String> {
    input("file", id, label, settings)
}

pub fn key(id: &str, label: &str, settings: Input) -> Result<Field, String> {
    input("key", id, label, settings)
}

/// Select the first option when no initial value is supplied.
pub fn choice(
    id: &str,
    label: &str,
    options: Vec<String>,
    initial_value: Option<String>,
) -> Result<Field, String> {
    checked(Field::Choice {
        id: id.into(),
        label: label.into(),
        initial_value: initial_value.or_else(|| options.first().cloned()),
        options,
    })
}

#[cfg(test)]
#[path = "unit/palette.rs"]
mod tests;
