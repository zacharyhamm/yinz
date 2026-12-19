use super::*;
use hegel::generators;

const BUDGET: usize = 72;

/// Shorten `aliases`, and check what every caller relies on.
fn check(aliases: &BTreeSet<String>) -> HashMap<String, String> {
    let shown = excerpts(aliases.clone(), BUDGET);
    assert_eq!(shown.len(), aliases.len());
    let distinct: HashSet<_> = shown.values().collect();
    assert_eq!(distinct.len(), aliases.len(), "{shown:#?}");
    for excerpt in shown.values() {
        assert!(cost(excerpt) <= BUDGET, "{excerpt}");
        assert!(width(excerpt) <= BUDGET, "{excerpt}");
    }
    shown
}

/// Aliases assembled from a few repeated parts, so that they share long runs and differ at
/// several places.
#[hegel::test]
fn excerpts_tell_every_alias_from_the_others(tc: hegel::TestCase) {
    let parts = [
        "common-".repeat(12),
        "x".repeat(40),
        "é".repeat(30),
        "雪".repeat(20),
        "east".into(),
        "west".into(),
        "a".into(),
        "b".into(),
        "-".into(),
    ];
    let alias = || {
        let picks = tc.draw(
            generators::vecs(generators::integers::<usize>().min_value(0).max_value(8))
                .min_size(1)
                .max_size(12),
        );
        let middle: String = picks.iter().map(|pick| parts[*pick].as_str()).collect();
        format!("{}{middle}", "host".repeat(20))
    };
    let aliases: BTreeSet<_> = (0..12).map(|_| alias()).collect();
    check(&aliases);
}

#[test]
fn excerpts_show_the_text_around_every_difference() {
    let (head, middle, tail) = ("common".repeat(20), "m".repeat(60), "t".repeat(60));
    let alias = |region: &str, unit: &str| format!("{head}-{region}-{middle}-{unit}-{tail}");
    let aliases: BTreeSet<_> = ["east", "west"]
        .iter()
        .flat_map(|region| ["unit1", "unit2"].map(|unit| alias(region, unit)))
        .collect();
    let shown = check(&aliases);
    for region in ["east", "west"] {
        for unit in ["unit1", "unit2"] {
            let excerpt = &shown[&alias(region, unit)];
            assert!(excerpt.contains(region), "{excerpt}");
            assert!(excerpt.contains(unit), "{excerpt}");
        }
    }
}

#[test]
fn excerpts_need_no_mark_when_a_few_positions_are_enough() {
    // The longest alias first differs from another one at 40 positions, too many to show.
    let aliases: BTreeSet<_> = (0..40)
        .map(|n| {
            let text: String = (0..60)
                .map(|at| if at == n { '!' } else { 'z' })
                .flat_map(|c| [c, '-', '-', '-'])
                .collect();
            format!("{text}{n}")
        })
        .collect();
    for excerpt in check(&aliases).values() {
        assert!(!excerpt.ends_with(']'), "{excerpt}");
    }
}

#[test]
fn excerpts_mark_aliases_that_no_short_text_can_tell_apart() {
    // They differ only in how often one character repeats.
    let aliases: BTreeSet<_> = (100..200).map(|n| "a".repeat(n)).collect();
    for excerpt in check(&aliases).values() {
        assert!(excerpt.ends_with(']'), "{excerpt}");
    }
}

#[test]
fn a_lone_alias_shows_its_start() {
    let alias = "host".repeat(50);
    let shown = check(&[alias.clone()].into());
    assert!(shown[&alias].starts_with("hosthost"));
    assert!(shown[&alias].ends_with('…'));
}
