//! Shared terminal-cell geometry for native and plugin tab bars.
use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthChar;

/// Session-local group identity; IDs also preserve creation order across resurrection.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabGroupInfo {
    pub id: u32,
    pub name: String,
}

/// What stands between the names of a tab that several projects share.
const NAME_SEPARATOR: &str = " + ";
/// The same text inside a name, which non-breaking spaces keep from separating anything.
const PLUS_IN_NAME: &str = "\u{a0}+\u{a0}";

/// A tab's whole title, in the parts that a bar needs to shorten it.
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TabTitle {
    /// What leads the name, with a blank after it: a bell, the ID of a lone pane.
    pub before: String,
    /// The name, or those of all the projects that share the tab.
    pub names: Vec<String>,
    /// What follows the name, with a blank before it: a number, how a lone pane ended.
    pub after: String,
    /// What follows a shortened name instead. It can have a number that `after` does not, for tabs
    /// that look alike without what is left out.
    pub after_short: String,
}

impl TabTitle {
    /// A title that is a name and nothing else.
    pub fn of(name: String) -> Self {
        Self {
            names: vec![name],
            ..Self::default()
        }
    }

    /// The names in a label from [`Self::label`].
    pub fn split_names(label: &str) -> Vec<String> {
        let names = label.split(NAME_SEPARATOR);
        names
            .map(|name| name.replace(PLUS_IN_NAME, NAME_SEPARATOR))
            .collect()
    }

    /// The label that [`Self::split_names`] takes apart.
    pub fn label(names: &[String]) -> String {
        let names: Vec<_> = names
            .iter()
            .map(|name| name.replace(NAME_SEPARATOR, PLUS_IN_NAME))
            .collect();
        names.join(NAME_SEPARATOR)
    }

    /// Everything on one line.
    pub fn whole(&self) -> String {
        let names = self.names.join(NAME_SEPARATOR);
        format!("{}{names}{}", self.before, self.after)
    }

    /// The names in at most this many columns. Those left out at the end are counted: `a + b +2`.
    /// The first is shortened if it does not fit, and with `cut_last` so is the last one shown.
    ///
    /// `ellipsize` returns a text as it is if it fits in a number of columns, or else a start of it
    /// and an ellipsis.
    pub fn names_within(
        &self,
        columns: usize,
        cut_last: bool,
        ellipsize: impl Fn(&str, usize) -> String,
    ) -> String {
        let mut best = String::new();
        for shown in 1..=self.names.len() {
            let names = self.names[..shown].join(NAME_SEPARATOR);
            let count = match self.names.len() - shown {
                0 => String::new(),
                hidden => format!(" +{hidden}"),
            };
            let text = ellipsize(&names, columns.saturating_sub(count.len()));
            // A cut name must show at least two of its characters.
            let start = names.len() - self.names[shown - 1].len();
            let readable = || {
                let kept = text.trim_end_matches('…').get(start..);
                kept.is_some_and(|kept| kept.chars().count() > 1)
            };
            if shown == 1 || text == names || (cut_last && readable()) {
                best = text + &count;
            }
            // One more name can still fit in the columns of the count.
            if ellipsize(&names, columns) != names {
                break;
            }
        }
        best
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabTarget {
    Tab(usize),
    Reveal(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabCell<T> {
    pub x: usize,
    pub width: usize,
    pub text: String,
    pub active: bool,
    pub focused: bool,
    pub target: T,
}

/// Measure terminal columns by summing the widths of individual characters.
pub fn cell_width(text: &str) -> usize {
    text.chars().map(|ch| ch.width().unwrap_or(0)).sum()
}

/// Agent's window: grow rightward then leftward around `keep`, reserving overflow arrows.
pub fn overflow(
    labels: &[String],
    width: usize,
    active: usize,
    focus: Option<usize>,
    keep: usize,
) -> Vec<TabCell<TabTarget>> {
    if labels.is_empty() || width == 0 {
        return vec![];
    }
    let keep = keep.min(labels.len() - 1);
    let widths: Vec<usize> = labels.iter().map(|label| cell_width(label)).collect();
    if widths.iter().sum::<usize>() <= width {
        return lay_out(labels, 0, labels.len(), width, active, focus);
    }

    // Grow the window outward from `keep` — rightward first, so the tabs after
    // the one you are on are what you see — until nothing more fits, leaving a
    // two columns for each arrow and divider the window will need.
    let mut start = keep;
    let mut end = keep + 1;
    let mut used = widths[keep];
    loop {
        // Counted even for an edge the next step would reach, which only ever
        // leaves a column spare.
        let arrows = usize::from(start > 0) + usize::from(end < labels.len());
        let room = width.saturating_sub(arrows * 2);
        if end < labels.len() && used + widths[end] <= room {
            used += widths[end];
            end += 1;
        } else if start > 0 && used + widths[start - 1] <= room {
            start -= 1;
            used += widths[start];
        } else {
            break;
        }
    }
    lay_out(labels, start, end, width, active, focus)
}

/// Print-ready cells for the tabs in `start..end`, with an arrow on either
/// side that has tabs hidden past it.
fn lay_out(
    labels: &[String],
    start: usize,
    end: usize,
    width: usize,
    active: usize,
    focus: Option<usize>,
) -> Vec<TabCell<TabTarget>> {
    let arrow_width = (usize::from(start > 0) + usize::from(end < labels.len())) * 2;
    // At least one column belongs to the label, even when neither arrow fits.
    let arrows = width > arrow_width;
    let mut cells = Vec::new();
    let mut x = 0;
    let mut push = |text: String, active: bool, focused: bool, target: TabTarget| {
        let width = cell_width(&text);
        cells.push(TabCell {
            x,
            width,
            text,
            active,
            focused,
            target,
        });
        x += width;
    };
    if arrows && start > 0 {
        push("←│".into(), false, false, TabTarget::Reveal(start - 1));
    }
    for (tab, label) in labels.iter().enumerate().take(end).skip(start) {
        let mut text = label.clone();
        if end == start + 1 {
            let room = width.saturating_sub(if arrows { arrow_width } else { 0 });
            let mut used = 0;
            text = label
                .chars()
                .take_while(|ch| {
                    used += ch.width().unwrap_or(0);
                    used <= room
                })
                .collect();
            if text.trim().is_empty() {
                text = "…".into();
            }
        }
        push(text, tab == active, focus == Some(tab), TabTarget::Tab(tab));
    }
    if arrows && end < labels.len() {
        push("→│".into(), false, false, TabTarget::Reveal(end));
    }
    cells
}

/// A builtin bar's left-click target in local cells.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TabHit {
    pub row: usize,
    pub columns: std::ops::Range<usize>,
    pub target: String,
}

/// The local QUIC endpoint's round trips and outgoing packet counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuicStats {
    pub rtt_us: u64,
    pub min_rtt_us: u64,
    pub sent_packets: u64,
    pub lost_packets: u64,
}

impl QuicStats {
    /// Private custom message from the screen to the builtin bar showing the tooltip.
    pub const MESSAGE: &str = "quic-stats";
}

/// Private envelope between the two bundled bar runners and their own host.
/// Positions are session-wide, even for a strip showing only one group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BarLayout {
    pub size: (usize, usize),
    pub active: String,
    pub positions: Vec<(usize, String)>,
    /// None for a compact bar that addresses every tab across groups.
    pub group_order: Option<Vec<String>>,
    pub hits: Vec<TabHit>,
    /// Only request measurements while this viewer has the QUIC tooltip open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quic_tooltip: bool,
}

impl BarLayout {
    const PREFIX: &str = "\0yinz-bar\0";

    pub fn wrap(&self, output: String) -> String {
        match serde_json::to_string(self) {
            Ok(json) if json.len() <= 65536 => format!("{}{json}\0{output}", Self::PREFIX),
            _ => output,
        }
    }

    pub fn take(bytes: &mut Vec<u8>) -> Option<Self> {
        let rest = bytes.strip_prefix(Self::PREFIX.as_bytes())?;
        let end = rest.iter().position(|b| *b == 0)?;
        let layout = serde_json::from_slice(&rest[..end]).ok();
        bytes.drain(..Self::PREFIX.len() + end + 1);
        layout
    }
}

#[cfg(test)]
#[path = "unit/tab_bar.rs"]
mod tests;
