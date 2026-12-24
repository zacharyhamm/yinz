use std::collections::BTreeMap;
use unicode_width::UnicodeWidthStr;
use yinz_types::data::StyledText;

pub enum HintLevel {
    Plain,
    Emphasis,
    Emphasis2,
    Error,
    Success,
}

pub struct HintSegment {
    pub text: String,
    pub level: HintLevel,
}

impl HintSegment {
    fn plain(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Plain,
        }
    }
    fn emphasis(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Emphasis,
        }
    }
    fn emphasis_2(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Emphasis2,
        }
    }
    fn error(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Error,
        }
    }
    fn success(text: &str) -> Self {
        HintSegment {
            text: text.to_string(),
            level: HintLevel::Success,
        }
    }
}

#[derive(Copy, Clone)]
pub enum HintExitStatus {
    Code(i32),
    Exited,
}

#[derive(Copy, Clone)]
pub enum HintTier {
    Full,
    Medium,
    Minimal,
}

const ALL_TIERS: [HintTier; 3] = [HintTier::Full, HintTier::Medium, HintTier::Minimal];

fn level_index(level: &HintLevel) -> Option<usize> {
    match level {
        HintLevel::Plain => None,
        HintLevel::Emphasis => Some(0),
        HintLevel::Emphasis2 => Some(2),
        HintLevel::Error => Some(6),
        HintLevel::Success => Some(7),
    }
}

pub fn segments_to_styled_text(segments: &[HintSegment]) -> StyledText {
    let mut text = String::new();
    let mut indices: Vec<Vec<usize>> = vec![];
    let mut offset = 0;
    for segment in segments {
        let char_count = segment.text.chars().count();
        if let Some(level) = level_index(&segment.level) {
            if indices.len() <= level {
                indices.resize(level + 1, vec![]);
            }
            for position in offset..offset + char_count {
                indices[level].push(position);
            }
        }
        text.push_str(&segment.text);
        offset += char_count;
    }
    StyledText { text, indices }
}

pub fn rerun_segments(is_first_run: bool, tier: HintTier) -> Vec<HintSegment> {
    match tier {
        HintTier::Full => vec![
            HintSegment::plain(if is_first_run { " <" } else { "<" }),
            HintSegment::emphasis("ENTER"),
            HintSegment::plain(">"),
            HintSegment::plain(if is_first_run { " run, " } else { " re-run, " }),
            HintSegment::plain("<"),
            HintSegment::emphasis("ESC"),
            HintSegment::plain(">"),
            HintSegment::plain(" drop to shell, "),
            HintSegment::plain("<"),
            HintSegment::emphasis("Ctrl-c"),
            HintSegment::plain(">"),
            HintSegment::plain(" exit "),
        ],
        HintTier::Medium => vec![
            HintSegment::plain("<"),
            HintSegment::emphasis("ENTER"),
            HintSegment::plain(">"),
            HintSegment::plain(if is_first_run { " run " } else { " re-run " }),
            HintSegment::plain("<"),
            HintSegment::emphasis("ESC"),
            HintSegment::plain(">"),
            HintSegment::plain(" shell "),
            HintSegment::plain("<"),
            HintSegment::emphasis("Ctrl-c"),
            HintSegment::plain(">"),
            HintSegment::plain(" exit"),
        ],
        HintTier::Minimal => vec![
            HintSegment::plain("<"),
            HintSegment::emphasis("ENTER"),
            HintSegment::plain(">"),
            HintSegment::plain(if is_first_run { " run" } else { " re-run" }),
        ],
    }
}

pub fn exit_code_segments(exit_status: HintExitStatus) -> Vec<HintSegment> {
    match exit_status {
        HintExitStatus::Code(exit_code) => {
            let exit_code_text = format!("{}", exit_code);
            let exit_code_segment = if exit_code == 0 {
                HintSegment::success(&exit_code_text)
            } else {
                HintSegment::error(&exit_code_text)
            };
            vec![
                HintSegment::plain(" [ "),
                HintSegment::plain("EXIT CODE: "),
                exit_code_segment,
                HintSegment::plain(" ] "),
            ]
        },
        HintExitStatus::Exited => vec![
            HintSegment::plain(" [ "),
            HintSegment::error("EXITED"),
            HintSegment::plain(" ] "),
        ],
    }
}

/// The `[ SUSPENDED ]` marker for a pane whose root process was stopped.
///
/// Its own segment list rather than a third `HintExitStatus`: the pane has not
/// exited, and reading it as an exit status is exactly the mistake the hint
/// exists to prevent.
pub fn suspended_marker_segments() -> Vec<HintSegment> {
    vec![
        HintSegment::plain(" [ "),
        HintSegment::emphasis_2("SUSPENDED"),
        HintSegment::plain(" ] "),
    ]
}

pub fn suspended_segments(tier: HintTier) -> Vec<HintSegment> {
    let mut segments = suspended_marker_segments();
    segments.extend(match tier {
        HintTier::Full => vec![
            HintSegment::plain("<"),
            HintSegment::emphasis("ENTER"),
            HintSegment::plain(">"),
            HintSegment::plain(" resume, "),
            HintSegment::plain("<"),
            HintSegment::emphasis("Ctrl-c"),
            HintSegment::plain(">"),
            HintSegment::plain(" exit "),
        ],
        HintTier::Medium => vec![
            HintSegment::plain("<"),
            HintSegment::emphasis("ENTER"),
            HintSegment::plain(">"),
            HintSegment::plain(" resume "),
            HintSegment::plain("<"),
            HintSegment::emphasis("Ctrl-c"),
            HintSegment::plain(">"),
            HintSegment::plain(" exit"),
        ],
        HintTier::Minimal => vec![
            HintSegment::plain("<"),
            HintSegment::emphasis("ENTER"),
            HintSegment::plain(">"),
            HintSegment::plain(" resume"),
        ],
    });
    segments
}

pub fn hover_segments(tier: HintTier) -> Vec<HintSegment> {
    match tier {
        HintTier::Full => vec![
            HintSegment::plain(" "),
            HintSegment::emphasis("Alt"),
            HintSegment::plain(" <"),
            HintSegment::emphasis("Click"),
            HintSegment::plain(">"),
            HintSegment::plain(" - group,"),
            HintSegment::plain(" "),
            HintSegment::emphasis("Alt"),
            HintSegment::plain(" <"),
            HintSegment::emphasis("Right-Click"),
            HintSegment::plain(">"),
            HintSegment::plain(" - ungroup all "),
        ],
        HintTier::Medium => vec![
            HintSegment::emphasis("Alt"),
            HintSegment::plain(" <"),
            HintSegment::emphasis("Click"),
            HintSegment::plain("> group, "),
            HintSegment::emphasis("Alt"),
            HintSegment::plain(" <"),
            HintSegment::emphasis("Right-Click"),
            HintSegment::plain("> ungroup"),
        ],
        HintTier::Minimal => vec![
            HintSegment::emphasis("Alt"),
            HintSegment::plain(" <"),
            HintSegment::emphasis("Click"),
            HintSegment::plain("> group"),
        ],
    }
}

/// The most columns of the shortest version of every hint for a bar beside a cutout, which keeps at
/// least this many for it.
pub const COMPACT_HINT_COLUMNS: usize = 15;

/// The bar that hints are for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HintBar {
    /// Takes the columns of a hint from its tabs and the new-tab button, so a hint that needs many
    /// has no shorter version here that would fit instead.
    Plain,
    /// Keeps columns for its indicators and hints alone.
    BesideCutout,
}

/// Every version of a hint by its columns, with the `compact` one only beside a cutout.
fn variants(
    tiers: impl Fn(HintTier) -> Vec<HintSegment>,
    compact: Vec<HintSegment>,
    bar: HintBar,
) -> BTreeMap<usize, StyledText> {
    ALL_TIERS
        .into_iter()
        .map(tiers)
        .chain((bar == HintBar::BesideCutout).then_some(compact))
        .map(|segments| {
            let styled_text = segments_to_styled_text(&segments);
            (styled_text.text.width(), styled_text)
        })
        .collect()
}

fn compact_hover_segments() -> Vec<HintSegment> {
    vec![
        HintSegment::emphasis("Alt-Click"),
        HintSegment::plain(" group"),
    ]
}

/// Dragging works with and without scroll resizing, so this names only that. It says what to drag,
/// because a drag inside a pane does not resize it.
fn compact_resize_segments(is_floating: bool) -> Vec<HintSegment> {
    if is_floating {
        vec![
            HintSegment::emphasis_2("Ctrl-drag"),
            HintSegment::plain(" edges"),
        ]
    } else {
        vec![
            HintSegment::plain("<"),
            HintSegment::emphasis_2("drag borders"),
            HintSegment::plain(">"),
        ]
    }
}

fn compact_suspended_segments() -> Vec<HintSegment> {
    vec![
        HintSegment::plain("<"),
        HintSegment::emphasis("ENTER"),
        HintSegment::plain("> resume"),
    ]
}

pub fn hover_hint_variants(bar: HintBar) -> BTreeMap<usize, StyledText> {
    variants(hover_segments, compact_hover_segments(), bar)
}

pub fn resize_segments(
    is_floating: bool,
    mouse_scroll_resize: bool,
    tier: HintTier,
) -> Vec<HintSegment> {
    if !mouse_scroll_resize {
        return match (is_floating, tier) {
            (true, HintTier::Full) => vec![
                HintSegment::plain(" "),
                HintSegment::emphasis_2("Ctrl"),
                HintSegment::plain(" <"),
                HintSegment::emphasis_2("drag borders"),
                HintSegment::plain("> to resize "),
            ],
            (false, HintTier::Full) => vec![
                HintSegment::plain(" <"),
                HintSegment::emphasis_2("drag borders"),
                HintSegment::plain("> to resize "),
            ],
            (true, HintTier::Medium) => vec![
                HintSegment::plain(" <"),
                HintSegment::emphasis_2("Ctrl"),
                HintSegment::plain(" "),
                HintSegment::emphasis_2("drag borders"),
                HintSegment::plain("> resize "),
            ],
            (false, HintTier::Medium) => vec![
                HintSegment::plain(" <"),
                HintSegment::emphasis_2("drag borders"),
                HintSegment::plain("> resize "),
            ],
            (true, HintTier::Minimal) => vec![
                HintSegment::plain(" <"),
                HintSegment::emphasis_2("Ctrl"),
                HintSegment::plain(" "),
                HintSegment::emphasis_2("drag borders"),
                HintSegment::plain("> "),
            ],
            (false, HintTier::Minimal) => vec![
                HintSegment::plain(" <"),
                HintSegment::emphasis_2("drag borders"),
                HintSegment::plain("> "),
            ],
        };
    }

    match tier {
        HintTier::Full => {
            if is_floating {
                vec![
                    HintSegment::plain(" "),
                    HintSegment::emphasis_2("Ctrl"),
                    HintSegment::plain(" <"),
                    HintSegment::emphasis_2("MouseScroll"),
                    HintSegment::plain("> or "),
                    HintSegment::emphasis_2("Ctrl"),
                    HintSegment::plain(" <"),
                    HintSegment::emphasis_2("drag borders"),
                    HintSegment::plain("> to resize "),
                ]
            } else {
                vec![
                    HintSegment::plain(" "),
                    HintSegment::emphasis_2("Ctrl"),
                    HintSegment::plain(" <"),
                    HintSegment::emphasis_2("MouseScroll"),
                    HintSegment::plain("> or <"),
                    HintSegment::emphasis_2("drag borders"),
                    HintSegment::plain("> to resize "),
                ]
            }
        },
        HintTier::Medium => {
            if is_floating {
                vec![
                    HintSegment::plain(" <"),
                    HintSegment::emphasis_2("Ctrl"),
                    HintSegment::plain(" "),
                    HintSegment::emphasis_2("MouseScroll"),
                    HintSegment::plain("/"),
                    HintSegment::emphasis_2("drag borders"),
                    HintSegment::plain("> resize "),
                ]
            } else {
                vec![
                    HintSegment::plain(" <"),
                    HintSegment::emphasis_2("Ctrl"),
                    HintSegment::plain(" "),
                    HintSegment::emphasis_2("MouseScroll"),
                    HintSegment::plain(">/<"),
                    HintSegment::emphasis_2("drag borders"),
                    HintSegment::plain("> resize "),
                ]
            }
        },
        HintTier::Minimal => {
            if is_floating {
                vec![
                    HintSegment::plain(" <"),
                    HintSegment::emphasis_2("Ctrl"),
                    HintSegment::plain(" "),
                    HintSegment::emphasis_2("MouseScroll"),
                    HintSegment::plain("/"),
                    HintSegment::emphasis_2("drag borders"),
                    HintSegment::plain("> "),
                ]
            } else {
                vec![
                    HintSegment::plain(" <"),
                    HintSegment::emphasis_2("Ctrl"),
                    HintSegment::plain(" "),
                    HintSegment::emphasis_2("MouseScroll"),
                    HintSegment::plain(">/<"),
                    HintSegment::emphasis_2("drag borders"),
                    HintSegment::plain("> "),
                ]
            }
        },
    }
}

pub fn resize_hint_variants(
    is_floating: bool,
    mouse_scroll_resize: bool,
    bar: HintBar,
) -> BTreeMap<usize, StyledText> {
    variants(
        |tier| resize_segments(is_floating, mouse_scroll_resize, tier),
        compact_resize_segments(is_floating),
        bar,
    )
}

pub fn held_hint_variants(
    is_first_run: bool,
    exit_status: Option<HintExitStatus>,
    bar: HintBar,
) -> BTreeMap<usize, StyledText> {
    let tiers = |tier| {
        let mut segments = exit_status.map_or_else(Vec::new, exit_code_segments);
        segments.extend(rerun_segments(is_first_run, tier));
        segments
    };
    // Without the exit code, which leaves no room for the key.
    let compact = rerun_segments(is_first_run, HintTier::Minimal);
    variants(tiers, compact, bar)
}

pub fn suspended_hint_variants(bar: HintBar) -> BTreeMap<usize, StyledText> {
    variants(suspended_segments, compact_suspended_segments(), bar)
}

#[cfg(test)]
#[path = "unit/hint_text_tests.rs"]
mod tests;
