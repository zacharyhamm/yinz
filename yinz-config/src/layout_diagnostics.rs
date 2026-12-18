//! Terminal-styled text for layouts that fail to parse.
use crate::config::{ConfigError, KdlError};
use miette::{GraphicalReportHandler, NamedSource, Report};
use yinz_runtime::errors::prelude::*;
use yinz_types::data::LayoutParsingError;

const HELP: &str = "https://github.com/zacharyhamm/yinz/tree/main/example/layouts";
const SYNTAX_HINT: &str = concat!(
    "Failed to deserialize KDL node. \nPossible reasons:\n",
    "- Missing `;` after a node name, eg. { node; another_node; }\n",
    "- Missing quotations (\") around an argument node eg. { first_node \"argument_node\"; }\n",
    "- Missing an equal sign (=) between node arguments on a title line. eg. argument=\"value\"\n",
    "- Found an extraneous equal sign (=) between node child arguments and their values. eg. { argument=\"value\" }"
);

/// Parse layout source and render its error. A valid layout renders as an empty string.
pub fn format_source(source: &str) -> Result<String> {
    // A filename enables contents_file reads; diagnostics have no filesystem authority.
    match crate::kdl::layout::from_kdl(source, None, None, None) {
        Ok(_) => Ok(String::new()),
        Err(ConfigError::KdlError(error)) => format_error(LayoutParsingError::KdlError {
            kdl_error: Box::new(error.into()),
            file_name: "parse_layout_api".into(),
            source_code: source.to_owned(),
        }),
        Err(_) => format_error(LayoutParsingError::SyntaxError),
    }
}

/// Render a parser error with its source excerpt and a help link.
pub fn format_error(error: LayoutParsingError) -> Result<String> {
    let LayoutParsingError::KdlError {
        mut kdl_error,
        file_name,
        source_code,
    } = error
    else {
        return Ok(SYNTAX_HINT.into());
    };
    kdl_error.help_message = Some(HELP.into());
    let report = Report::from(KdlError::from(*kdl_error))
        .with_source_code(NamedSource::new(file_name, source_code));
    let mut output = String::new();
    GraphicalReportHandler::new()
        .render_report(&mut output, report.as_ref())
        .context("render layout diagnostic")?;
    Ok(output)
}

#[cfg(test)]
#[path = "unit/layout_diagnostics.rs"]
mod tests;
