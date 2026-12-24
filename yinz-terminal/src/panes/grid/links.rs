//! Links for the URLs in a grid's text.
//!
//! They are read from the rows about to be rendered, never from the order in which the text was
//! printed. An application may repaint only the cells that changed, move rows or place them with
//! the cursor, and a link always has to open the URL the pane shows.

use super::Grid;
use crate::panes::link_handler::LinkHandler;
use crate::panes::terminal_character::{LinkAnchor, RcCharacterStyles, TerminalCharacter};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;
use yinz_types::position::Position;

/// The longest URL that becomes a link, and the most text read on either side of the viewport for
/// a wrapped line that continues there. Explicit OSC 8 links are not limited by it.
const MAX_URL_CELLS: usize = 8 * 1024;
/// Parentheses open at once in a URL. Text full of them would be read again from each one.
const MAX_OPEN_PARENTHESES: usize = 8;
const URL_SCHEMES: [&str; 4] = ["https://", "http://", "ftp://", "mailto:"];

fn ends_url(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(
            c,
            '"' | '\'' | '`' | '<' | '>' | '{' | '}' | '“' | '”' | '⏎'
        )
        // Box drawing and block elements: the borders of tables and panels.
        || ('\u{2500}'..='\u{259f}').contains(&c)
}

/// The scheme that starts at the beginning of `text`.
fn scheme_at(text: impl Iterator<Item = char> + Clone) -> Option<&'static str> {
    URL_SCHEMES.into_iter().find(|scheme| {
        let mut text = text.clone();
        scheme
            .chars()
            .all(|c| text.next().is_some_and(|t| t.eq_ignore_ascii_case(&c)))
    })
}

/// Where the URL whose scheme ends at `from` ends, without the punctuation of the text around it.
fn url_end(text: &[char], from: usize) -> usize {
    let mut end = from;
    let mut open_parentheses = Vec::new();
    // Brackets belong to a URL only around an IPv6 host.
    let mut in_ipv6_host = false;
    for (at, c) in text.iter().enumerate().skip(from) {
        match c {
            '[' if at == from => in_ipv6_host = true,
            ']' if in_ipv6_host => in_ipv6_host = false,
            '[' | ']' => break,
            '(' if open_parentheses.len() == MAX_OPEN_PARENTHESES => break,
            '(' => open_parentheses.push(at),
            ')' if open_parentheses.pop().is_none() => break,
            c if ends_url(*c) => break,
            _ => {},
        }
        end = at + 1;
    }
    if let Some(unclosed) = open_parentheses.first() {
        end = *unclosed;
    }
    while end > from && matches!(text[end - 1], '.' | ',' | ';' | ':' | '!' | '?' | '*') {
        end -= 1;
    }
    end
}

/// Whether what follows `scheme` can be opened, so that prose about schemes is not linked.
fn has_target(scheme: &str, rest: &[char]) -> bool {
    match scheme {
        "mailto:" => rest.contains(&'@'),
        "ftp://" => !rest.is_empty(),
        _ => {
            let host: String = rest
                .iter()
                .take_while(|c| !matches!(c, '/' | '?' | '#'))
                .collect();
            let has_port = host.rsplit_once(':').is_some_and(|(name, port)| {
                !name.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
            });
            !host.is_empty()
                && (rest.contains(&'.')
                    || has_port
                    || host.starts_with('[')
                    || host.eq_ignore_ascii_case("localhost"))
        },
    }
}

/// The URLs in a line of text, in order.
fn find_urls(text: &[char]) -> Vec<Range<usize>> {
    let mut urls = Vec::new();
    let mut searched = 0;
    while let Some(colon) = text[searched..].iter().position(|c| *c == ':') {
        let colon = searched + colon;
        let url = URL_SCHEMES.into_iter().find_map(|scheme| {
            let start = colon.checked_sub(scheme.find(':')?)?;
            let from = start + scheme.len();
            (start >= searched && scheme_at(text[start..].iter().copied()) == Some(scheme))
                .then(|| (scheme, start, from, url_end(text, from)))
        });
        searched = colon + 1;
        if let Some((scheme, start, from, end)) = url {
            searched = searched.max(end);
            if end - start <= MAX_URL_CELLS && has_target(scheme, &text[from..end]) {
                urls.push(start..end);
            }
        }
    }
    urls
}

impl Grid {
    /// The table this grid's link anchors index.
    pub fn links(&self) -> Rc<RefCell<LinkHandler>> {
        self.link_handler.clone()
    }

    /// The URL that the cell at a viewport position links to, detected or set with OSC 8, as of the
    /// last render.
    pub fn link_at(&self, position: &Position) -> Option<String> {
        let row = self
            .viewport
            .get(usize::try_from(position.line.get()).ok()?)?;
        let (shown, _) = row.cells_within(self.width);
        let mut end = 0;
        let cell = row.columns.range(..shown).find(|cell| {
            end += cell.width();
            end > position.column.get()
        })?;
        let links = self.link_handler.borrow();
        links.uri(cell.styles.link_anchor).map(str::to_owned)
    }

    /// Link every URL in the rows the next render reads, and unlink cells whose URL is gone. A
    /// link the application set with OSC 8 is left alone.
    pub(super) fn refresh_detected_links(&mut self) {
        self.detected_links.start_render();
        self.link_refreshes = self.link_refreshes.wrapping_add(1);
        self.relinked_rows.clear();
        let mut changed = self.output_buffer.changed_rows(self.viewport.len());
        if self.output_buffer.shifted_up() > 0
            && let Some(first) = changed.first_mut()
        {
            // The row above it scrolled away, maybe with the start of a URL.
            *first = true;
        }
        let mut start = 0;
        while start < changed.len() {
            let mut end = start + 1;
            while end < changed.len() && self.url_may_continue_into(end) {
                end += 1;
            }
            // A change can also have joined these rows to their neighbors, or split them off.
            let near = start.saturating_sub(1)..(end + 1).min(changed.len());
            if changed[near].contains(&true) {
                self.refresh_links_of_line(start..end);
            }
            start = end;
        }
    }

    /// Whether the viewport row `y` continues the text of the row above it.
    fn url_may_continue_into(&self, y: usize) -> bool {
        let (above, row) = (&self.viewport[y - 1], &self.viewport[y]);
        if row.continues_url == Some(false) {
            return false;
        }
        if !row.starts_line() {
            return !above.is_cut_within(self.width);
        }
        // Full-screen applications also wrap text themselves. Two rows that are full only show
        // that they belong together by how they were printed.
        let is_url_cell =
            |cell: Option<&TerminalCharacter>| cell.is_some_and(|cell| !ends_url(cell.character));
        if row.continues_url.is_none() || !is_url_cell(row.columns.front()) {
            return false;
        }
        let (cells, width) = above.cells_within(self.width);
        above.printed_width.map(|printed| printed.get() as usize) == Some(width)
            && is_url_cell(
                cells
                    .checked_sub(1)
                    .and_then(|last| above.columns.get(last)),
            )
            && scheme_at(row.columns.iter().map(|cell| cell.character)).is_none()
    }

    /// Whether text at the start of the viewport row `y`, which the terminal wrapped, would go on
    /// a URL that begins above it.
    pub(super) fn url_reaches_end_of_row_above(&self, y: usize) -> bool {
        let mut goes_on = self.viewport.get(y).is_some_and(|row| !row.starts_line());
        let mut text: Vec<char> = self
            .viewport
            .range(..y.min(self.viewport.len()))
            .rev()
            .chain(self.lines_above.iter().rev())
            .take_while(|row| std::mem::replace(&mut goes_on, !row.starts_line()))
            .flat_map(|row| row.columns.iter().rev())
            .map(|cell| cell.character)
            .take_while(|c| !ends_url(*c))
            .take(MAX_URL_CELLS)
            .collect();
        text.reverse();
        text.iter()
            .enumerate()
            .filter(|(_, c)| **c == ':')
            .any(|(colon, _)| {
                URL_SCHEMES.into_iter().any(|scheme| {
                    let start = scheme.find(':').and_then(|at| colon.checked_sub(at));
                    start.is_some_and(|start| {
                        scheme_at(text[start..].iter().copied()) == Some(scheme)
                    })
                })
            })
    }

    /// Refresh the links of the viewport rows that hold one line of text.
    fn refresh_links_of_line(&mut self, rows: Range<usize>) {
        // The line can begin in the scrollback, which keeps a very long one as several rows, and
        // go on below a viewport that is scrolled up.
        let first = &self.viewport[0];
        let mut goes_on =
            rows.start == 0 && !first.starts_line() && first.continues_url != Some(false);
        let mut first_above = self.lines_above.len();
        let mut cells_above = 0;
        while goes_on && cells_above < MAX_URL_CELLS && first_above > 0 {
            first_above -= 1;
            let row = &self.lines_above[first_above];
            cells_above += row.columns.len();
            goes_on = !row.starts_line();
        }
        let above = self
            .lines_above
            .range(first_above..)
            .flat_map(|row| &row.columns)
            .skip(cells_above.saturating_sub(MAX_URL_CELLS));
        let cells_above = cells_above.min(MAX_URL_CELLS);
        let below = self
            .lines_below
            .iter()
            .filter(|_| rows.end == self.viewport.len())
            .take_while(|row| !row.starts_line())
            .flat_map(|row| &row.columns)
            .take(MAX_URL_CELLS);
        // A pane that became narrower keeps the cells beyond its edge, but does not show them.
        let columns = self.width;
        let cells = |with_hidden: bool| {
            above
                .clone()
                .chain(self.viewport.range(rows.clone()).flat_map(move |row| {
                    let end = if with_hidden {
                        row.columns.len()
                    } else {
                        row.cells_within(columns).0
                    };
                    row.columns.range(..end)
                }))
                .chain(below.clone())
        };
        // Most lines have neither a URL nor a link to remove, and finding out does not need the
        // row's width. Cells printed with one pen share
        // their styles, so only the first of them is looked into.
        let mut pen: Option<&RcCharacterStyles> = None;
        let has_url_or_link = cells(true).any(|cell| {
            if cell.character == ':' {
                return true;
            }
            if pen.is_some_and(|pen| pen.ptr_eq(&cell.styles)) {
                return false;
            }
            pen = Some(&cell.styles);
            matches!(cell.styles.link_anchor, Some(LinkAnchor::Start(_)))
        });
        if !has_url_or_link {
            return;
        }

        let handler = self.link_handler.clone();
        let mut handler = handler.borrow_mut();
        let first = cells_above;
        let shown = self
            .viewport
            .range(rows.clone())
            .map(|row| row.cells_within(columns).0)
            .sum::<usize>();
        let cells: Vec<_> = cells(false).collect();
        let text: Vec<_> = cells.iter().map(|cell| cell.character).collect();
        let mut links: Vec<(Range<usize>, LinkAnchor)> = Vec::new();
        for url in find_urls(&text) {
            if url.end <= first || url.start >= first + shown {
                continue;
            }
            let mut uri = String::new();
            for cell in &cells[url.clone()] {
                cell.push_text_to(&mut uri);
            }
            let link = handler.link_to_url_in_pane(uri, &mut self.detected_links, || {
                let viewport = self.viewport.iter().flat_map(|row| &row.columns);
                viewport
                    .filter_map(|cell| cell.styles.link_anchor)
                    .chain(links.iter().map(|(_, link)| *link))
                    .filter_map(|link| match link {
                        LinkAnchor::Start(index) => Some(index),
                        LinkAnchor::End => None,
                    })
                    .collect::<HashSet<_>>()
            });
            links.push((url, link));
        }

        let mut links = links.into_iter().peekable();
        let mut at = first;
        for y in rows {
            let mut changed = false;
            let row = &mut self.viewport[y];
            let shown = row.cells_within(columns).0;
            for cell in row.columns.range_mut(..shown) {
                while links.next_if(|(url, _)| url.end <= at).is_some() {}
                let link = links
                    .peek()
                    .filter(|(url, _)| url.start <= at)
                    .map(|(_, link)| *link);
                at += 1;
                let current = cell.styles.link_anchor;
                let link = match (current, link) {
                    (Some(LinkAnchor::Start(index)), _) if !handler.is_detected(index) => continue,
                    (_, Some(link)) => link,
                    (Some(LinkAnchor::Start(_)), None) => LinkAnchor::End,
                    (_, None) => continue,
                };
                if current != Some(link) {
                    cell.styles.update(|styles| styles.link_anchor = Some(link));
                    changed = true;
                }
            }
            if changed {
                self.output_buffer.update_line(y);
                self.relinked_rows.push(y);
            }
        }
    }
}

#[cfg(test)]
#[path = "../unit/links.rs"]
mod tests;
