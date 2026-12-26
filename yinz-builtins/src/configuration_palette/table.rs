//! Tables that read the configuration when they open, and search it while the user types.

use super::{
    action,
    format::{display, plain},
    search::{limited, Query, Searched},
    RESULTS,
};
use std::{cell::RefCell, rc::Rc};
use yinz_plugin_sdk::{
    palette::{ActionList, Choice, Column, Outcome, Page, Request, Response, Source},
    Error, Host,
};

/// The columns that explain the rows. A narrow palette can leave these out, but never a value.
const EXPLANATIONS: [&str; 2] = ["What it does", "What it colors"];

/// A header, its width or none for the column that takes the rest, and its most lines.
pub(super) type Columns<'a> = &'a [(&'a str, Option<usize>, usize)];

/// A list whose rows come from one reading while the user types. The host asks again with the
/// same text to refresh the page, which reads again.
pub(super) fn searched<T: 'static>(
    title: &str,
    description: &str,
    columns: Columns<'_>,
    read: impl Fn(&mut Host<'_>, &Request) -> Result<T, Error> + 'static,
    rows: impl Fn(&Rc<T>, &Query) -> Vec<Choice> + 'static,
) -> Outcome {
    let shown: RefCell<Option<(String, Rc<T>)>> = RefCell::default();
    let source = Source::new(move |host, request| {
        let last = shown.borrow_mut().take();
        let reading = match last.filter(|(query, _)| *query != request.query) {
            Some((_, reading)) => reading,
            None => Rc::new(read(host, &request).map_err(Error::into_user)?),
        };
        let rows = rows(&reading, &Query::new(&request.query));
        *shown.borrow_mut() = Some((request.query, reading));
        Ok(Outcome::Actions(rows))
    });
    let columns = columns.iter().map(|(header, width, max_lines)| Column {
        header: (*header).into(),
        width: *width,
        max_lines: *max_lines,
        explains: EXPLANATIONS.contains(header),
    });
    Outcome::View(Page::Actions(ActionList {
        title: display(title),
        description: description.into(),
        columns: columns.collect(),
        source: Some(source),
        ..Default::default()
    }))
}

/// Where a list without a search text shows a row.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Top,
    Entry,
    /// An entry that is gone, below the others.
    Removed,
    /// Only a search shows it.
    Found,
    Bottom,
}

pub(super) struct Row {
    place: Place,
    searched: Searched,
    choice: Choice,
}

impl Row {
    /// An entry of the table. The first cell is its label.
    pub fn entry(
        id: &str,
        cells: &[&str],
        searched: Searched,
        run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
    ) -> Self {
        let mut choice = action(&plain(id), cells.first().unwrap_or(&""), run);
        choice.cells = Some(cells.iter().map(|cell| plain(cell)).collect());
        Self {
            place: Place::Entry,
            searched,
            choice,
        }
    }

    /// An entry that is gone. The table fills in the cells that it does not have.
    pub fn removed(
        id: &str,
        cells: &[&str],
        searched: Searched,
        run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
    ) -> Self {
        Self {
            place: Place::Removed,
            ..Self::entry(id, cells, searched, run)
        }
    }

    /// Show the entry only as a search result.
    pub fn found(self) -> Self {
        Self {
            place: Place::Found,
            ..self
        }
    }

    /// A command above the entries.
    pub fn top(
        id: &str,
        label: &str,
        description: &str,
        run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
    ) -> Self {
        let mut choice = action(id, label, run);
        choice.description = description.into();
        Self {
            place: Place::Top,
            searched: Searched::new(label, &[], &[], description),
            choice,
        }
    }

    /// A command below the entries.
    pub fn bottom(
        id: &str,
        label: &str,
        description: &str,
        run: impl Fn(&mut Host<'_>, Request) -> Response + 'static,
    ) -> Self {
        Self {
            place: Place::Bottom,
            ..Self::top(id, label, description, run)
        }
    }

    /// A line of text above the entries.
    pub fn status(id: &str, text: &str) -> Self {
        let mut row = Self::top(id, text, "", |_, _| Ok(Outcome::Fields(Default::default())));
        row.choice.status = true;
        row
    }
}

/// A list of commands and entries. The commands stay in reach however many entries there are.
pub(super) fn list(
    title: &str,
    description: &str,
    columns: Columns<'_>,
    read: impl Fn(&mut Host<'_>, &Request) -> Result<Vec<Row>, Error> + 'static,
) -> Outcome {
    let width = columns.len();
    let read = move |host: &mut Host<'_>, request: &Request| {
        let mut rows = read(host, request)?;
        for cells in rows.iter_mut().filter_map(|row| row.choice.cells.as_mut()) {
            cells.resize(width.max(cells.len()), String::new());
        }
        Ok(rows)
    };
    searched(title, description, columns, read, |rows, query| {
        if !query.is_empty() {
            let ranked = rows.iter().enumerate();
            let ranked =
                ranked.filter_map(|(index, row)| Some((query.rank(&row.searched)?, index)));
            let mut found: Vec<_> = ranked.collect();
            found.sort_unstable();
            return limited(found, RESULTS, |(_, index)| rows[index].choice.clone());
        }
        let all = |place| rows.iter().filter(move |row| row.place == place);
        let entries: Vec<_> = all(Place::Entry).chain(all(Place::Removed)).collect();
        let commands = all(Place::Top).count() + all(Place::Bottom).count();
        let entries = limited(entries, RESULTS - commands.min(RESULTS), |row| {
            row.choice.clone()
        });
        let choice = |row: &Row| row.choice.clone();
        all(Place::Top)
            .map(choice)
            .chain(entries)
            .chain(all(Place::Bottom).map(choice))
            .collect()
    })
}
