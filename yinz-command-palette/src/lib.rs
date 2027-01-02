//! The native command palette and the prompt picker it hosts.
//!
//! `CommandPalette` is not a pane: the screen owns one per client and draws it over the tab.
//! It lives beside `yinz-panes` rather than in it, so the pane layer does not build the agent
//! timeline, Markdown and fuzzy-matching crates only the palette uses.

#![forbid(unsafe_code)]

pub mod command_palette;
pub mod prompt_picker;
