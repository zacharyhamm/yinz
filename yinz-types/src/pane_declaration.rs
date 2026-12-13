//! A plugin’s pane declaration before applying its load configuration.
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneDeclaration {
    None,
    Always,
    /// Declared unless the load configuration maps `key` to exactly `value`.
    Unless {
        key: String,
        value: String,
    },
}

impl PaneDeclaration {
    pub fn applies(&self, configuration: &BTreeMap<String, String>) -> bool {
        match self {
            Self::None => false,
            Self::Always => true,
            Self::Unless { key, value } => configuration.get(key) != Some(value),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::None => "none".to_owned(),
            Self::Always => "always".to_owned(),
            Self::Unless { key, value } => format!("unless {key}={value}"),
        }
    }
}
