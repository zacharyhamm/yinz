mod component_coordinates;
mod nested_list;
mod ribbon;
mod table;
mod text;

use crate::panes::grid::Grid;
use regex::Regex;
use std::sync::LazyLock;
use vte;
use yinz_runtime::errors::prelude::*;
use yinz_types::style::Style;

use component_coordinates::{is_too_high, is_too_wide, Coordinates};
use nested_list::{nested_list, parse_nested_list_items};
use ribbon::ribbon;
use table::table;
use text::{parse_text, parse_text_params, stringify_text, text, Text};

// Padding must not expand a small DCS payload into an unbounded allocation in the host.
const MAX_PADDED_CELLS: usize = 1024 * 1024;

macro_rules! parse_next_param {
    ($next_param:expr_2021, $type:ident, $component_name:expr_2021, $item_name:expr_2021) => {{
        $next_param
            .and_then(|stringified_param| stringified_param.parse::<$type>().ok())
            .with_context(|| format!("{} must have {}", $component_name, $item_name))?
    }};
}

macro_rules! parse_vte_bytes {
    ($self:expr_2021, $encoded_component:expr_2021) => {{
        let mut vte_parser = vte::Parser::new();
        vte_parser.advance($self.grid, &$encoded_component);
    }};
}

#[derive(Debug)]
pub struct UiComponentParser<'a> {
    grid: &'a mut Grid,
    style: Style,
    arrow_fonts: bool,
}

impl<'a> UiComponentParser<'a> {
    pub fn new(grid: &'a mut Grid, style: Style, arrow_fonts: bool) -> Self {
        UiComponentParser {
            grid,
            style,
            arrow_fonts,
        }
    }
    pub fn parse(&mut self, bytes: Vec<u8>) -> Result<()> {
        // The stages of parsing:
        // 1. We decode the bytes to utf8 and get something like (as a String): `component_name;111;222;333`
        // 2. We split this string by `;` to get at the parameters themselves
        // 3. We extract the component name, and then behave according to the component
        // 4. Some components interpret their parameters as bytes, and so have another layer of
        //    utf8 decoding, others would take them verbatim, some will act depending on their
        //    placement (eg. the `table` component treats the first two parameters as integers for
        //    the columns/rows of the table, and then treats the rest of the component as utf8
        //    encoded bytes, each one representing one cell in the table)
        // 5. Each component parses its parameters, creating a String of ANSI instructions of its
        //    own representing instructions to create the component
        // 6. Finally, we take this string, encode it back into bytes and pass it back through the ANSI
        //    parser (our `Grid`) in order to create a representation of it on screen
        let mut params: Vec<String> = String::from_utf8_lossy(&bytes)
            .split(';')
            .map(|c| c.to_owned())
            .collect();
        let mut params_iter = params.iter_mut().peekable();
        let component_name = params_iter
            .next()
            .with_context(|| "ui component must have a name".to_string())?;

        // parse coordinates
        let mut component_coordinates = None;
        if let Some(coordinates) = params_iter.peek() {
            component_coordinates = self.parse_coordinates(coordinates)?;
            if component_coordinates.is_some() {
                let _ = params_iter.next(); // we just peeked, let's consume the coords now
            }
        }

        if component_name == "table" {
            let columns = parse_next_param!(params_iter.next(), usize, "table", "columns");
            if columns == 0 {
                return Err(anyhow!("table must have at least one column"));
            }
            let rows = parse_next_param!(params_iter.next(), usize, "table", "rows");
            let stringified_params = parse_text_params(params_iter);
            let encoded_table = table(
                columns,
                rows,
                stringified_params,
                &self.style,
                component_coordinates,
            )?;
            parse_vte_bytes!(self, encoded_table);
            Ok(())
        } else if component_name == "ribbon" {
            let stringified_params = parse_text_params(params_iter)
                .into_iter()
                .next()
                .with_context(|| "a ribbon must have text".to_string())?;
            let encoded_text = ribbon(
                stringified_params,
                &self.style,
                self.arrow_fonts,
                component_coordinates,
            );
            parse_vte_bytes!(self, encoded_text);
            Ok(())
        } else if component_name == "nested_list" {
            let nested_list_items = parse_nested_list_items(params_iter);
            let encoded_nested_list =
                nested_list(nested_list_items, &self.style, component_coordinates)?;
            parse_vte_bytes!(self, encoded_nested_list);
            Ok(())
        } else if component_name == "text" {
            let stringified_params = parse_text_params(params_iter)
                .into_iter()
                .next()
                .with_context(|| {
                    format!(
                        "text must have, well, text... (raw component: {:?})",
                        String::from_utf8_lossy(&bytes)
                    )
                })?;
            let encoded_text = text(stringified_params, &self.style, component_coordinates);
            parse_vte_bytes!(self, encoded_text);
            Ok(())
        } else {
            Err(anyhow!("Unknown component: {}", component_name))
        }
    }
    fn parse_coordinates(&self, coordinates: &str) -> Result<Option<Coordinates>> {
        static RE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(\d*)/(\d*)/(\d*)/(\d*)$").expect("literal coordinate pattern")
        });
        match RE.captures(coordinates) {
            Some(captures) => {
                let x = captures[1].parse::<usize>().with_context(|| {
                    format!(
                        "Failed to parse x coordinates for string: {:?}",
                        coordinates
                    )
                })?;
                let y = captures[2].parse::<usize>().with_context(|| {
                    format!(
                        "Failed to parse y coordinates for string: {:?}",
                        coordinates
                    )
                })?;
                // Clamped to the room left in the pane. A component placed with
                // coordinates is absolute, and the host pads it out to the width it
                // was given: a full-width run asked for at an indented `x` would
                // otherwise spill past the right edge, wrap, and - on the bottom row
                // - scroll the pane's whole frame up by one line underneath the
                // plugin, which then hit-tests a row off.
                let width = captures[3]
                    .parse::<usize>()
                    .ok()
                    .map(|width| width.min(self.grid.width.saturating_sub(x)));
                let height = captures[4]
                    .parse::<usize>()
                    .ok()
                    .map(|height| height.min(self.grid.height.saturating_sub(y)));
                Ok(Some(Coordinates {
                    x,
                    y,
                    width,
                    height,
                }))
            },
            _ => Ok(None),
        }
    }
}

fn parse_flag(stringified: &mut String, flag: char) -> bool {
    const FLAG_CHARS: [char; 3] = ['x', 'z', 'd'];
    let prefix_len = stringified
        .chars()
        .take_while(|c| FLAG_CHARS.contains(c))
        .count();
    if let Some(position) = stringified[..prefix_len].find(flag) {
        stringified.remove(position);
        true
    } else {
        false
    }
}

fn parse_selected(stringified: &mut String) -> bool {
    parse_flag(stringified, 'x')
}

fn parse_opaque(stringified: &mut String) -> bool {
    parse_flag(stringified, 'z')
}

fn parse_disabled(stringified: &mut String) -> bool {
    parse_flag(stringified, 'd')
}

fn parse_indices(stringified: &mut String) -> Vec<Vec<usize>> {
    stringified
        .rfind('$')
        .map(|last_position| stringified.drain(0..=last_position).collect::<String>())
        .map(|indices_string| {
            let mut all_indices = vec![];
            let raw_indices_for_each_variant = indices_string.split('$');
            for index_string in raw_indices_for_each_variant {
                let indices_for_variant = index_string
                    .split(',')
                    .filter_map(|s| s.parse::<usize>().ok())
                    .collect();
                all_indices.push(indices_for_variant)
            }
            all_indices
        })
        .unwrap_or_default()
}
