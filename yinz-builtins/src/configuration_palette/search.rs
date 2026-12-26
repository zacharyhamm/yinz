//! Ranks settings, sections, entries and key bindings by how well they match the search text.

use super::action;
use yinz_plugin_sdk::{
    palette::{Choice, Outcome, Values, MAX_DISPLAY_BYTES},
    types::data::{KeyModifier, KeyWithModifier},
};

/// Shorter words match only at the start of a word, so that `ui` does not find `Quit`.
const ANYWHERE: usize = 3;
/// Words that say what to do and not with what, as in `turn off the mouse`.
const FILLERS: [&str; 13] = [
    "change",
    "configure",
    "disable",
    "enable",
    "how",
    "my",
    "off",
    "on",
    "set",
    "the",
    "to",
    "turn",
    "use",
];

/// The text to search. Keep the exact spelling of case-sensitive variable names.
#[derive(Default)]
pub(super) struct Searched {
    label: String,
    variable_name: Option<String>,
    /// What the configuration file and users call it. A whole name is as good as the label.
    names: Vec<String>,
    /// Its category, section or actions.
    keywords: Vec<String>,
    help: String,
    chords: Vec<KeyWithModifier>,
}

impl Searched {
    pub fn new(label: &str, names: &[&str], keywords: &[&str], help: &str) -> Self {
        let all = |texts: &[&str]| {
            let texts = texts.iter().map(|text| normalize(text));
            texts.filter(|text| !text.is_empty()).collect()
        };
        Self {
            label: normalize(label),
            variable_name: None,
            names: all(names),
            keywords: all(keywords),
            help: normalize(help),
            chords: vec![],
        }
    }

    pub fn with_variable_name(mut self, name: Option<&str>) -> Self {
        self.variable_name = name.map(str::to_owned);
        self
    }

    pub fn with_keyword(mut self, keyword: &str) -> Self {
        self.keywords.push(normalize(keyword));
        self
    }

    pub fn with_chords<'a>(self, chords: impl Iterator<Item = &'a str>) -> Self {
        Self {
            chords: chords.filter_map(|chord| chord.parse().ok()).collect(),
            ..self
        }
    }
}

/// What the user typed.
pub(super) struct Query {
    literal: String,
    text: String,
    /// The same without the words that do not tell what to look for.
    told: String,
    /// The words of that.
    words: Vec<String>,
    chord: Option<Chord>,
}

/// A key at the end of the text, as in `normal: Alt f`.
struct Chord {
    key: KeyWithModifier,
    /// The words before it.
    words: Vec<String>,
}

impl Query {
    pub fn new(text: &str) -> Self {
        let literal = text.to_owned();
        // A label copied from a list can end in this.
        let text = text.trim().trim_end_matches('…');
        let keys = split_chords(text);
        let chord = (0..keys.len()).find_map(|start| {
            Some(Chord {
                key: keys[start..].join(" ").parse().ok()?,
                words: words(&without_fillers(&keys[..start].join(" "))),
            })
        });
        let text = normalize(text);
        let told = match without_fillers(&text) {
            told if told.is_empty() => text.clone(),
            told => told,
        };
        Self {
            literal,
            words: words(&told),
            text,
            told,
            chord,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn starts(&self, name: &str) -> bool {
        let name = normalize(name);
        name.starts_with(&self.text) || name.starts_with(&self.told)
    }

    /// Whether each word of the query starts one of the text. Two letters start too many.
    pub fn starts_words(&self, text: &str) -> bool {
        let text = normalize(text);
        let starts = |word: &String| word.chars().count() >= ANYWHERE && starts_word(&text, word);
        !self.words.is_empty() && self.words.iter().all(starts)
    }

    /// Break normalized ties before applying the row and byte limits.
    pub fn sort_key(&self, searched: &Searched) -> Option<(u8, bool)> {
        if searched.variable_name.as_ref() == Some(&self.literal) {
            return Some((0, false));
        }
        Some((self.rank(searched)?, true))
    }

    /// How well the text matches. Lower is better.
    pub fn rank(&self, searched: &Searched) -> Option<u8> {
        let text = self.rank_text(searched);
        let Some(chord) = self.chord.as_ref().filter(|_| !searched.chords.is_empty()) else {
            return text;
        };
        let pressed = searched.chords.contains(&chord.key) && searched.names_hold(&chord.words);
        // `Alt l` is a key and not the start of `Alt Left`. A key alone can also be a word.
        if !chord.key.key_modifiers.is_empty() {
            return pressed.then_some(0);
        }
        if pressed {
            return Some(text.unwrap_or(3).min(3));
        }
        text
    }

    fn rank_text(&self, searched: &Searched) -> Option<u8> {
        let label = &searched.label;
        let all = |found: &dyn Fn(&String) -> bool| self.words.iter().all(found);
        let is = |name: &String| *name == self.text || *name == self.told;
        if *label == self.text {
            Some(0)
        } else if is(label) || searched.names.iter().any(is) {
            Some(1)
        } else if self.starts(label) {
            Some(2)
        } else if self.words.is_empty() {
            None
        } else if all(&|word| starts_word(label, word)) {
            Some(3)
        } else if all(&|word| holds(label, word)) {
            Some(4)
        } else if searched.names_hold(&self.words) {
            Some(5)
        } else {
            all(&|word| holds(&searched.help, word) || searched.name_holds(word)).then_some(6)
        }
    }
}

impl Searched {
    fn name_holds(&self, word: &str) -> bool {
        let mut others = self.names.iter().chain(&self.keywords);
        holds(&self.label, word) || others.any(|name| holds(name, word))
    }

    fn names_hold(&self, words: &[String]) -> bool {
        words.iter().all(|word| self.name_holds(word))
    }
}

fn normalize(text: &str) -> String {
    let text = text.to_lowercase().replace('_', " ");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn words(text: &str) -> Vec<String> {
    let text = normalize(text);
    let words = text.split_whitespace();
    let words = words.map(|word| word.trim_end_matches([':', ',']));
    let words = words.filter(|word| !word.is_empty());
    words.map(str::to_owned).collect()
}

fn without_fillers(text: &str) -> String {
    let text = normalize(text);
    let words = text.split(' ').filter(|word| !FILLERS.contains(word));
    words.collect::<Vec<_>>().join(" ")
}

fn holds(text: &str, word: &str) -> bool {
    if word.chars().count() < ANYWHERE {
        return starts_word(text, word);
    }
    // `sounds` finds `sound` too.
    let one = word.strip_suffix('s');
    let one = one.filter(|one| one.chars().count() >= ANYWHERE);
    text.contains(word) || one.is_some_and(|one| starts_word(text, one))
}

fn starts_word(text: &str, word: &str) -> bool {
    let symbol = !word.starts_with(char::is_alphanumeric);
    text.match_indices(word)
        .any(|(index, _)| symbol || !text[..index].ends_with(char::is_alphanumeric))
}

/// The text by words, with `Alt+f` as `Alt f`.
fn split_chords(text: &str) -> Vec<String> {
    let mut parts = vec![];
    for word in text.split_whitespace() {
        let mut rest = word;
        while let Some(end) = rest.find(['+', '-'])
            && rest.len() > end + 1
            && rest[..end].parse::<KeyModifier>().is_ok()
        {
            parts.push(rest[..end].to_owned());
            rest = &rest[end + 1..];
        }
        // `Ctrl+C` is the usual way to write a key without Shift.
        parts.push(if rest.len() == word.len() {
            rest.to_owned()
        } else {
            rest.to_lowercase()
        });
    }
    parts
}

/// Upper bound for a configuration row in compact JSON. These choices have no
/// aliases or resolved errors. Allow for field names, punctuation, status, four
/// cells and a palette handle with a 20-digit serial. Text is already sanitized.
pub(super) fn action_bytes(choice: &Choice) -> usize {
    let strings = [&choice.id, &choice.label, &choice.description]
        .into_iter()
        .chain(choice.cells.iter().flatten());
    160 + strings
        .map(|s| {
            s.len()
                + s.bytes()
                    .filter(|b| matches!(b, b'"' | b'\\' | b'\n' | b'\t'))
                    .count()
        })
        .sum::<usize>()
}

/// Leave room for the page title, static help, columns, source and narrowing hint.
/// The caller reserves the commands that must stay above and below the entries.
pub(super) fn limited<T>(
    found: Vec<T>,
    limit: usize,
    reserved: usize,
    row: impl Fn(T) -> Choice,
) -> Vec<Choice> {
    let mut bytes = (MAX_DISPLAY_BYTES - 8192).saturating_sub(reserved);
    let count = found.len();
    let mut rows = Vec::with_capacity(limit.min(count));
    for item in found.into_iter().take(limit) {
        let choice = row(item);
        let Some(left) = bytes.checked_sub(action_bytes(&choice)) else {
            break;
        };
        bytes = left;
        rows.push(choice);
    }
    if rows.len() == count || limit == 0 {
        return rows;
    }
    rows.truncate(limit - 1);
    let shown = rows.len();
    let text = format!("Showing {shown} of {count}. Type more to narrow.");
    rows.push(status("status:more", text));
    rows
}

/// A line of text between the results.
pub(super) fn status(id: &str, text: String) -> Choice {
    let mut row = action(id, &text, |_, _| Ok(Outcome::Fields(Values::new())));
    row.label = text;
    row.status = true;
    row
}
