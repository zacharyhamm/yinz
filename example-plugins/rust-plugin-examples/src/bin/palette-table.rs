#![forbid(unsafe_code)]

use yinz_plugin_sdk::{
    palette::{self, ActionList, Choice, Column, Outcome, Page, Root},
    Capabilities, Host, Plugin,
};
struct Table;
fn text(title: &str, text: &str) -> Outcome {
    Outcome::View(Page::Text {
        title: title.into(),
        text: text.into(),
    })
}
fn records() -> Outcome {
    let mut row = Choice::new("42", "Record 42: Unicode rendering", |_, _| {
        Ok(text("Record 42", "Opened the original table action."))
    });
    row.aliases = vec!["雪".into(), "Zoë".into()];
    row.cells=Some(["42","Feature","Unicode 雪 and 🦀: a long subject demonstrating aligned metadata and wrapping across three lines, with an ellipsis when this subject exceeds the available space in the command palette. More details continue here to demonstrate truncation.","Zoë","2026-10-29 12:00"].map(String::from).into());
    let jump = Choice::new("jump", "Jump to number…", |_, _| {
        Ok(text(
            "Jump",
            "An ordinary full-width action in a table view.",
        ))
    });
    let columns = [
        ("Number", Some(8)),
        ("Type", Some(10)),
        ("Subject", None),
        ("Submitter", Some(14)),
        ("Updated (UTC)", Some(16)),
    ]
    .into_iter()
    .map(|(header, width)| Column {
        header: header.into(),
        width,
        max_lines: if width.is_none() { 3 } else { 1 },
        ..Default::default()
    })
    .collect();
    Outcome::View(Page::Actions(ActionList {
        title: "Records".into(),
        actions: vec![row, jump],
        columns,
        ..Default::default()
    }))
}
impl Plugin for Table {
    const CAPABILITIES: Capabilities = Capabilities {
        palette: true,
        ..Capabilities::NONE
    };
    fn load(&mut self, _: std::collections::BTreeMap<String, String>, h: &mut Host<'_>) {
        let root = Root::Static(vec![Choice::new(
            "records",
            "Open table example",
            |_, _| Ok(records()),
        )]);
        if let Err(error) = palette::register(h, "table-example", "Table example", root) {
            h.log(&error.to_string());
        }
    }
}
fn main() -> Result<(), yinz_plugin_sdk::Error> {
    yinz_plugin_sdk::run(Table)
}

#[cfg(test)]
#[path = "../unit/palette-table.rs"]
mod tests;
