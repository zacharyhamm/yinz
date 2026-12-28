//! Check the compiled test inventory using the same selection as the merge gate.
//! Parsing Rust source misses feature gates, generated tests, and nextest filters.

mod budgets;

use crate::{flags, integration_test, test};
use anyhow::{bail, ensure, Context};
use serde::Deserialize;
use std::{collections::BTreeMap, ffi::OsString};
use xshell::{cmd, Shell};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Registry {
    cases: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    linux: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize)]
struct Inventory {
    #[serde(rename = "rust-suites")]
    binaries: BTreeMap<String, Binary>,
}

#[derive(Deserialize)]
struct Binary {
    testcases: BTreeMap<String, Test>,
}

#[derive(Deserialize)]
struct Test {
    ignored: bool,
    #[serde(rename = "filter-match")]
    filter: Filter,
}

#[derive(Deserialize)]
struct Filter {
    status: String,
    reason: Option<String>,
}

fn discover(
    sh: &Shell,
    args: &[&str],
    config: &toml::Table,
    profile: &str,
) -> anyhow::Result<Inventory> {
    let cargo = crate::cargo()?;
    let schedules = Schedule::read(config, profile)?;
    // Ignored suites have timeout overrides too. Registry::select still
    // rejects ignored tests, independently of nextest's filter.
    let list = |filter: &str| -> anyhow::Result<Inventory> {
        let mut command = cmd!(sh, "{cargo} nextest list").args(args).args([
            "--message-format",
            "json",
            "--run-ignored",
            "all",
        ]);
        if !filter.is_empty() {
            command = command.args(["-E", filter]);
        }
        let json = command
            .read()
            .context("list compiled tests with cargo-nextest")?;
        serde_json::from_str(&json).context("read nextest inventory")
    };
    // Keep exact-name checks separate. A timeout mismatch must not make a
    // valid test name look stale. A name shared by two binaries may also be
    // scheduled only in one of them.
    for schedule in schedules {
        schedule.verify(&list(&schedule.filter)?, profile)?;
    }
    let resources = if cfg!(target_os = "linux") {
        budgets::constraints(config, profile).join(" & ")
    } else {
        String::new()
    };
    let inventory = list(&resources)?;
    inventory.verify_resources(profile)?;
    Ok(inventory)
}

impl Inventory {
    fn verify_resources(&self, profile: &str) -> anyhow::Result<()> {
        for (binary, suite) in &self.binaries {
            for (name, test) in &suite.testcases {
                ensure!(
                    test.filter.status == "matches"
                        || test.filter.reason.as_deref() == Some("default-filter"),
                    "{binary} {name} lacks its required timeout or reservation in \
                     .config/nextest.toml profile {profile}. Check the first matching \
                     override for each setting against xtask/src/regressions/budgets.rs"
                );
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct Selection {
    unit: Vec<String>,
    integration: Vec<String>,
}

impl Registry {
    fn read(sh: &Shell) -> anyhow::Result<Self> {
        let manifest = sh
            .read_file(".config/regressions.toml")
            .context("read regression registry")?;
        toml::from_str(&manifest).context("parse regression registry")
    }

    fn select(&self, unit: &Inventory, integration: &Inventory) -> anyhow::Result<Selection> {
        let mut index = BTreeMap::<_, Vec<_>>::new();
        for (suite, whole_app) in [(unit, false), (integration, true)] {
            for (binary, details) in &suite.binaries {
                for (name, test) in &details.testcases {
                    let leaf = name
                        .rsplit("::")
                        .next()
                        .context("empty nextest test name")?;
                    index
                        .entry(leaf)
                        .or_default()
                        .push((binary, name, test, whole_app));
                }
            }
        }
        let mut selection = Selection::default();
        let mut errors = Vec::new();
        ensure!(!self.cases.is_empty(), "empty regression inventory");
        for (case, names) in self
            .cases
            .iter()
            .chain(self.linux.iter().filter(|_| cfg!(target_os = "linux")))
        {
            if names.is_empty() {
                errors.push(format!("{case} has no checks"));
            }
            for suffix in names {
                // A crate or module move should not require touching the registry.
                // If two binaries compile the same module, the binary ID can
                // disambiguate even identical full test names.
                let leaf = suffix.rsplit("::").next().context("empty test suffix")?;
                let matches: Vec<_> = index
                    .get(leaf)
                    .into_iter()
                    .flatten()
                    .filter(|(binary, name, _, _)| {
                        format!("{binary}::{name}")
                            .strip_suffix(suffix)
                            .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with("::"))
                    })
                    .collect();
                match matches.as_slice() {
                    [] => errors.push(format!("{case} missing {suffix}")),
                    [(binary, name, test, whole_app)] => {
                        if test.ignored || test.filter.status != "matches" {
                            errors.push(format!("{case} ignored or filtered out {binary} {name}"));
                            continue;
                        }
                        let tests = if *whole_app {
                            &mut selection.integration
                        } else {
                            &mut selection.unit
                        };
                        tests.push(format!("(binary_id(={binary}) & test(={name}))"));
                    },
                    _ => errors.push(format!(
                        "{case} ambiguous test {suffix}, qualify its module or binary"
                    )),
                }
            }
        }
        if !errors.is_empty() {
            bail!(
                "update .config/regressions.toml or restore coverage\n{}",
                errors.join("\n")
            );
        }
        for tests in [&mut selection.unit, &mut selection.integration] {
            tests.sort();
            tests.dedup();
        }
        Ok(selection)
    }
}

/// Leaf names follow tests across moves. Verification of the compiled inventory
/// handles ambiguity and makes sure the tests actually run.
pub(crate) fn test_names(sh: &Shell) -> anyhow::Result<std::collections::HashSet<String>> {
    let registry = Registry::read(sh)?;
    Ok(registry
        .cases
        .values()
        .chain(registry.linux.values())
        .flatten()
        .filter_map(|name| name.rsplit("::").next().map(str::to_owned))
        .collect())
}

#[derive(Default)]
struct Schedule<'a> {
    rules: BTreeMap<&'a str, &'a str>,
    filter: String,
}

/// Keep the conjunctions on the path to each literal. A sibling union
/// alternative (even a regex matching the same name) cannot witness it.
/// Leave predicate matching to nextest and reject unsupported operators.
fn exact_branches(filter: &str) -> anyhow::Result<Vec<(&str, String)>> {
    let filter = filter.trim();
    let mut depth = 0usize;
    let mut intersection = None;
    let mut chars = filter.char_indices();
    while let Some((i, ch)) = chars.next() {
        match ch {
            '/' if filter[..i].ends_with('(') => loop {
                match chars.next().context("unterminated filter regex")?.1 {
                    '/' => break,
                    '\\' => {
                        chars.next().context("unterminated escape")?;
                    },
                    _ => {},
                }
            },
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1).context("unbalanced filter")?,
            '|' | '+' if depth == 0 => {
                let mut branches = exact_branches(&filter[..i])?;
                branches.extend(exact_branches(&filter[i + 1..])?);
                return Ok(branches);
            },
            '&' if depth == 0 => intersection = Some(i),
            _ => {},
        }
    }
    ensure!(depth == 0, "unbalanced filter");
    if let Some(i) = intersection {
        let (left, right) = (filter[..i].trim(), filter[i + 1..].trim());
        let mut branches = exact_branches(left)?;
        for (_, branch) in &mut branches {
            *branch = format!("{branch} & ({right})");
        }
        branches.extend(
            exact_branches(right)?
                .into_iter()
                .map(|(name, branch)| (name, format!("{left} & {branch}"))),
        );
        return Ok(branches);
    }
    if let Some(group) = filter.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        return exact_branches(group);
    }
    let (predicate, value) = filter
        .strip_suffix(')')
        .and_then(|s| s.split_once('('))
        .context("expected nextest predicate")?;
    ensure!(
        matches!(predicate, "test" | "binary" | "package" | "binary_id")
            && (value.starts_with('/') && value.ends_with('/')
                || !value.contains(['(', ')', '\\'])),
        "unsupported scheduling predicate {filter}"
    );
    if predicate == "test"
        && let Some(name) = value.strip_prefix('=')
    {
        Ok(vec![(name, filter.to_owned())])
    } else {
        Ok(Vec::new())
    }
}

impl<'a> Schedule<'a> {
    fn read(config: &'a toml::Table, profile: &str) -> anyhow::Result<Vec<Self>> {
        let Some(overrides) = config
            .get("profile")
            .and_then(|v| v.get(profile))
            .and_then(|v| v.get("overrides"))
            .and_then(|v| v.as_array())
        else {
            return Ok(Vec::new());
        };
        let mut batches: Vec<Self> = Vec::new();
        for rule in overrides {
            let Some(filter) = rule.get("filter").and_then(|v| v.as_str()) else {
                continue;
            };
            if !filter.contains("test(=") {
                continue;
            }
            let branches = exact_branches(filter).with_context(|| format!(
                "cannot verify exact selectors in profile {profile}, use separate overrides: {filter}"
            ))?;
            let mut names = std::collections::BTreeSet::new();
            for &(name, _) in &branches {
                ensure!(
                    names.insert(name),
                    "duplicate exact test {name} in .config/nextest.toml profile {profile}, use separate overrides for each binary: {filter}"
                );
            }
            if names.is_empty() {
                continue;
            }
            // Constraints sharing a test name may require different binaries.
            // Only intersect rules that address disjoint sets of names.
            let batch = match batches
                .iter_mut()
                .find(|batch| names.iter().all(|name| !batch.rules.contains_key(*name)))
            {
                Some(batch) => batch,
                None => batches.push_mut(Self::default()),
            };
            for (name, branch) in branches {
                if !batch.filter.is_empty() {
                    batch.filter.push_str(" & ");
                }
                batch
                    .filter
                    .push_str(&format!("(!(test(={name})) | ({branch}))"));
                batch.rules.insert(name, filter);
            }
        }
        Ok(batches)
    }

    fn verify(&self, inventory: &Inventory, profile: &str) -> anyhow::Result<()> {
        for (&name, rule) in &self.rules {
            ensure!(
                inventory.binaries.values().any(|b| b
                    .testcases
                    .get(name)
                    .is_some_and(|test| test.filter.status == "matches")),
                "stale exact filter for {name} in .config/nextest.toml profile {profile}: {rule}"
            );
        }
        Ok(())
    }
}

// Keep both the filter expression and the process argument list comfortably
// below OS limits. In particular, Linux limits a *single* argument to 32 pages.
const FILTER_BYTES: usize = 48 * 1024;

fn filters(tests: &[String]) -> anyhow::Result<Vec<String>> {
    let mut filters = Vec::new();
    let mut filter = String::new();
    for test in tests {
        ensure!(test.len() <= FILTER_BYTES, "test selector too long: {test}");
        if !filter.is_empty() {
            if filter.len() + " | ".len() + test.len() > FILTER_BYTES {
                filters.push(std::mem::take(&mut filter));
            } else {
                filter.push_str(" | ");
            }
        }
        filter.push_str(test);
    }
    if !filter.is_empty() {
        filters.push(filter);
    }
    Ok(filters)
}

fn args(filter: String) -> Vec<OsString> {
    vec![
        "-E".into(),
        filter.into(),
        "--no-tests".into(),
        "fail".into(),
    ]
}

pub fn verify(sh: &Shell, run: bool) -> anyhow::Result<()> {
    let _pd = sh.push_dir(crate::project_root());
    let registry = Registry::read(sh)?;
    // Some scheduled tests require Linux. All portable regression cases are
    // required on both platforms.
    let config = if cfg!(target_os = "linux") {
        let config = sh
            .read_file(".config/nextest.toml")
            .context("read nextest schedules")?;
        toml::from_str(&config).context("parse nextest configuration")?
    } else {
        toml::Table::new()
    };
    let unit = discover(sh, &test::gate_args(), &config, "unit").context("discover unit tests")?;
    let integration = discover(sh, integration_test::GATE_ARGS, &config, "default")
        .context("discover integration tests")?;
    let tests = registry.select(&unit, &integration)?;
    println!(
        ">> Regression inventory includes {} unit and {} integration tests",
        tests.unit.len(),
        tests.integration.len()
    );
    if !run {
        return Ok(());
    }
    for filter in filters(&tests.unit)? {
        test::test(
            sh,
            flags::Test { args: args(filter) },
            crate::test_run::TestPolicy::Check,
        )?;
    }
    for filter in filters(&tests.integration)? {
        let _threads = sh.push_env("NEXTEST_TEST_THREADS", "16");
        integration_test::integration_test(
            sh,
            flags::IntegrationTest {
                serial: false,
                args: args(filter),
            },
            crate::test_run::TestPolicy::Check,
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "unit/regressions.rs"]
mod tests;
