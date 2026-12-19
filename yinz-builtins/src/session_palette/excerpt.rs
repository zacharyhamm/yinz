//! Shortens SSH aliases so that each keeps the text that tells it from the others.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
};
use yinz_plugin_sdk::ui::text::width;

/// Characters shown before and after a difference, widest first.
const CONTEXTS: [(usize, usize); 6] = [(8, 24), (6, 12), (4, 8), (2, 4), (1, 2), (0, 1)];
const ELLIPSIS: char = '…';

/// Terminal columns, or half the encoded bytes if that is more. A budget in this unit bounds
/// both what a label occupies on screen and what it adds to a reply.
fn char_cost(c: char) -> usize {
    width(c.encode_utf8(&mut [0; 4])).max(c.len_utf8().div_ceil(2))
}

pub(super) fn cost(text: &str) -> usize {
    text.chars().map(char_cost).sum()
}

/// The start of `text`, with an ellipsis if it does not fit.
pub(super) fn head(text: &str, budget: usize) -> String {
    if cost(text) <= budget {
        return text.into();
    }
    let mut left = budget.saturating_sub(char_cost(ELLIPSIS));
    let mut short: String = text
        .chars()
        .take_while(|c| {
            let fits = char_cost(*c) <= left;
            left = left.saturating_sub(char_cost(*c));
            fits
        })
        .collect();
    short.push(ELLIPSIS);
    short
}

/// Shorten aliases that are each too long for `budget`. Different aliases get different excerpts.
pub(super) fn excerpts(aliases: BTreeSet<String>, budget: usize) -> HashMap<String, String> {
    let chars: Vec<Vec<char>> = aliases.iter().map(|a| a.chars().collect()).collect();
    let own = differences(&chars);
    // An alias agrees with another before the first character where they differ. Both show the
    // same text up to there, and both show that character.
    let shown = fit(&chars, budget, |index| &own[index])
        .or_else(|| {
            // Too many differences for the width: show the same few positions of every alias.
            let shared = separating_positions(&chars, budget)?;
            fit(&chars, budget, |_| &shared)
        })
        .unwrap_or_else(|| {
            aliases
                .iter()
                .map(|alias| {
                    let mut hasher = DefaultHasher::new();
                    alias.hash(&mut hasher);
                    let mark = format!(" [{:016x}]", hasher.finish());
                    head(alias, budget - mark.len()) + &mark
                })
                .collect()
        });
    aliases.into_iter().zip(shown).collect()
}

/// For each of the sorted `aliases`, every position where it first differs from another one.
fn differences(aliases: &[Vec<char>]) -> Vec<BTreeSet<usize>> {
    let shared: Vec<usize> = aliases
        .windows(2)
        .map(|pair| {
            pair[0]
                .iter()
                .zip(&pair[1])
                .take_while(|(a, b)| a == b)
                .count()
        })
        .collect();
    // Two sorted strings share what every neighbour pair between them shares.
    let outward = |pairs: &mut dyn Iterator<Item = &usize>| {
        pairs
            .scan(usize::MAX, |least, shared| {
                *least = (*least).min(*shared);
                Some(*least)
            })
            .collect::<Vec<_>>()
    };
    (0..aliases.len())
        .map(|index| {
            let mut points = outward(&mut shared[..index].iter().rev());
            points.extend(outward(&mut shared[index..].iter()));
            points.into_iter().collect()
        })
        .collect()
}

/// A few positions that tell every alias from every other, if the budget has room for them.
fn separating_positions(aliases: &[Vec<char>], budget: usize) -> Option<BTreeSet<usize>> {
    let longest = aliases.iter().map(Vec::len).max()?;
    let mut groups = vec![0; aliases.len()];
    let mut positions = BTreeSet::new();
    let mut count = 1;
    while count < aliases.len() {
        let split = |position: usize| {
            let mut ids = BTreeMap::new();
            aliases
                .iter()
                .zip(&groups)
                .map(|(alias, group)| {
                    let next = ids.len();
                    *ids.entry((*group, alias.get(position))).or_insert(next)
                })
                .collect::<Vec<usize>>()
        };
        let size = |groups: &[usize]| groups.iter().collect::<HashSet<_>>().len();
        let best = (0..longest)
            .rev()
            .max_by_key(|position| size(&split(*position)))?;
        groups = split(best);
        count = size(&groups);
        positions.insert(best);
        if positions.len() > budget {
            return None;
        }
    }
    Some(positions)
}

/// Show every alias around its points, with the widest context that fits all of them.
fn fit<'a>(
    aliases: &[Vec<char>],
    budget: usize,
    points: impl Fn(usize) -> &'a BTreeSet<usize>,
) -> Option<Vec<String>> {
    CONTEXTS.iter().find_map(|context| {
        aliases
            .iter()
            .enumerate()
            .map(|(index, alias)| {
                let points = points(index);
                let shown = if points.is_empty() {
                    head(&alias.iter().collect::<String>(), budget)
                } else {
                    around(alias, points, *context)
                };
                (cost(&shown) <= budget).then_some(shown)
            })
            .collect()
    })
}

fn around(alias: &[char], points: &BTreeSet<usize>, (before, after): (usize, usize)) -> String {
    let mut ranges: Vec<Range<usize>> = vec![];
    for point in points {
        let start = point.saturating_sub(before).min(alias.len());
        let end = (point + after).min(alias.len());
        match ranges.last_mut() {
            // An ellipsis is no shorter than the one character it would replace.
            Some(last) if start <= last.end + 1 => last.end = end,
            None if start <= 1 => ranges.push(0..end),
            _ => ranges.push(start..end),
        }
    }
    let mut shown = String::new();
    let mut next = 0;
    for mut range in ranges {
        if range.end + 1 == alias.len() {
            range.end += 1;
        }
        if range.start > next {
            shown.push(ELLIPSIS);
        }
        shown.extend(&alias[range.clone()]);
        next = range.end;
    }
    if next < alias.len() {
        shown.push(ELLIPSIS);
    }
    shown
}

#[cfg(test)]
#[path = "../unit/session_palette_excerpt.rs"]
mod tests;
