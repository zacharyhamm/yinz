use anyhow::{Context, Result};
use serde_json::Value;
use yinz_config::layout_diagnostics::{format_error, format_source};
use yinz_types::data::LayoutParsingError;

pub(super) fn format(value: Value) -> Result<String> {
    let output = match value {
        Value::String(source) if source == "SyntaxError" => {
            format_error(LayoutParsingError::SyntaxError)
        },
        Value::String(source) => format_source(&source),
        value => format_error(serde_json::from_value(value).context("invalid layout diagnostic")?),
    }?;
    anyhow::ensure!(
        output.len() <= super::MAX,
        "layout diagnostic exceeds output budget"
    );
    Ok(output)
}
