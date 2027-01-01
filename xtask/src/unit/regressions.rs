use super::*;

#[test]
fn every_demonstrated_regression_keeps_a_check() {
    use std::collections::BTreeSet;

    type Groups = BTreeMap<String, BTreeMap<String, Vec<String>>>;
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct History {
        yinz: Groups,
        upstream: Groups,
        checks: BTreeMap<String, Vec<String>>,
    }

    let root = crate::project_root();
    let read = |path| std::fs::read_to_string(root.join(path)).unwrap();
    let inventory: Registry = toml::from_str(&read(".config/regressions.toml")).unwrap();
    let history: History = toml::from_str(&read("docs/ci-history.toml")).unwrap();
    let mut registered: BTreeSet<_> = inventory
        .cases
        .keys()
        .chain(inventory.linux.keys())
        .filter_map(|key| key.strip_prefix("git-"))
        .collect();
    let mut external = BTreeMap::new();
    for (check, fixes) in history.checks {
        let (kind, name) = check.split_once('.').unwrap();
        assert!(!name.is_empty() && !fixes.is_empty(), "empty check {check}");
        match kind {
            "browser" => assert!(
                name.starts_with("default.") || name.starts_with("sections."),
                "unknown browser suite in {check}"
            ),
            "deno" | "python" => {
                let (file, test) = name.split_once("::").expect("file and test name");
                assert!(
                    !test.is_empty() && root.join(file).is_file(),
                    "missing {check}"
                );
            },
            "shell" => assert!(root.join(name).is_file(), "missing {check}"),
            "lint" | "const" | "build" | "sdk" | "fish" => {},
            _ => panic!("unknown external check {check}"),
        }
        for fix in fixes {
            assert!(
                external.insert(fix.clone(), kind.to_owned()).is_none(),
                "duplicate external check for {fix}"
            );
        }
    }
    let mut seen = BTreeSet::new();
    let mut active = 0;
    let mut detected = 0;
    for origin in [history.yinz, history.upstream] {
        for (category, group) in origin {
            assert!(matches!(
                category.as_str(),
                "bug" | "perf" | "ci" | "build" | "retired"
            ));
            for (evidence, fixes) in group {
                assert_eq!(category == "retired", evidence == "retired");
                for fix in fixes {
                    assert!(
                        (9..=40).contains(&fix.len()) && fix.bytes().all(|b| b.is_ascii_hexdigit()),
                        "invalid commit {fix}"
                    );
                    assert!(seen.insert(fix.clone()), "duplicate historical fix {fix}");
                    let compiled = registered.remove(fix.as_str());
                    let check = external.remove(&fix);
                    let valid = match evidence.as_str() {
                        "retired" | "unverified" => !compiled && check.is_none(),
                        "review" => check.is_none(),
                        "example" => {
                            category == "build"
                                && !compiled
                                && matches!(check.as_deref(), Some("build" | "lint"))
                        },
                        "hunk" | "segment" | "fault" | "baseline" | "type" => {
                            compiled && check.is_none()
                        },
                        "lint" if compiled => check.is_none(),
                        _ => !compiled && check.as_ref() == Some(&evidence),
                    };
                    assert!(valid, "missing or mismatched {evidence} check for {fix}");
                    active += usize::from(category != "retired");
                    detected += usize::from(!matches!(
                        evidence.as_str(),
                        "retired" | "unverified" | "review" | "example"
                    ));
                }
            }
        }
    }
    // The historical cohort is fixed at b2afd1e3d. Dropping a whole section
    // from both files used to silently pass the correspondence check above.
    assert_eq!(seen.len(), 3560);
    assert_eq!(active, 3012);
    assert!(detected * 10 >= active * 9, "{detected} of {active} fixes");
    assert!(registered.is_empty(), "unmatched cases {registered:?}");
    assert!(
        external.is_empty(),
        "unmatched external checks for {external:?}"
    );
}

fn inventory(name: &str, ignored: bool, status: &str) -> Inventory {
    serde_json::from_value(serde_json::json!({
        "rust-suites": {
            "package::bin/fixture": {
                "testcases": {
                    name: {"ignored": ignored, "filter-match": {"status": status}}
                }
            }
        }
    }))
    .unwrap()
}

fn registry(test: &str) -> Registry {
    toml::from_str(&format!("[cases]\nincident = [{test:?}]")).unwrap()
}

#[test]
fn large_regression_selections_preserve_every_test_and_never_run_unfiltered() {
    assert!(filters(&[]).unwrap().is_empty());
    let cases = vec!["a".repeat(FILTER_BYTES - 4), "b".into(), "c".into()];
    let batches = filters(&cases).unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].len(), FILTER_BYTES);
    assert_eq!(batches.join(" | "), cases.join(" | "));
    assert!(filters(&["a".repeat(FILTER_BYTES + 1)]).is_err());
}

#[test]
fn moving_a_test_keeps_coverage_but_ambiguity_requires_a_qualified_name() {
    let unit = inventory("old::name", false, "matches");
    let integration = inventory("new::name", false, "matches");
    assert!(registry("name").select(&unit, &integration).is_err());
    let tests = registry("new::name").select(&unit, &integration).unwrap();
    assert!(tests.unit.is_empty());
    assert_eq!(
        tests.integration,
        ["(binary_id(=package::bin/fixture) & test(=new::name))"]
    );
    let renamed = inventory("replacement::module::name", false, "matches");
    let other = inventory("some_other_name", false, "matches");
    assert_eq!(
        registry("name")
            .select(&renamed, &other)
            .unwrap()
            .unit
            .len(),
        1
    );
}

#[test]
fn a_shared_module_can_be_selected_in_its_own_binary() {
    let unit = inventory("shared::name", false, "matches");
    let mut other = inventory("shared::name", false, "matches");
    let binary = other.binaries.remove("package::bin/fixture").unwrap();
    other.binaries.insert("app::test".to_owned(), binary);
    assert!(registry("shared::name").select(&unit, &other).is_err());
    let selection = registry("app::test::shared::name")
        .select(&unit, &other)
        .unwrap();
    assert!(selection.unit.is_empty());
    assert_eq!(
        selection.integration,
        ["(binary_id(=app::test) & test(=shared::name))"]
    );
}

#[test]
fn missing_ignored_and_filtered_tests_cannot_count_as_regression_checks() {
    let other = inventory("another::test", false, "matches");
    for bad in [
        inventory("same_suffix_name", false, "matches"),
        inventory("name", true, "matches"),
        inventory("name", false, "mismatch"),
    ] {
        assert!(registry("name").select(&bad, &other).is_err());
    }
    for invalid in ["[cases]", "[cases]\nproblem = []"] {
        let registry: Registry = toml::from_str(invalid).unwrap();
        assert!(registry.select(&other, &other).is_err());
    }
    assert!(serde_json::from_str::<Inventory>("{}").is_err());
}

#[test]
fn nextest_budget_mismatches_fail_even_for_ignored_tests() {
    let mut unit = inventory("slow", true, "mismatch");
    for reason in ["expression", "unknown"] {
        unit.binaries
            .get_mut("package::bin/fixture")
            .unwrap()
            .testcases
            .get_mut("slow")
            .unwrap()
            .filter
            .reason = Some(reason.to_owned());
        let error = unit.verify_resources("unit").unwrap_err().to_string();
        assert!(error.contains("package::bin/fixture slow"), "{error}");
        assert!(error.contains("timeout"), "{error}");
    }
    inventory("slow", true, "matches")
        .verify_resources("unit")
        .unwrap();
}

#[test]
fn exact_schedules_match_the_correct_profile_even_for_separate_ignored_runs() {
    let config = toml::from_str(
        r#"
        [[profile.unit.overrides]]
        filter = 'binary(fixture) & (test(=slow) | test(some_prefix))'
        [[profile.default.overrides]]
        filter = 'test(=whole_app)'
        "#,
    )
    .unwrap();
    let schedules = Schedule::read(&config, "unit").unwrap();
    assert_eq!(schedules.len(), 1);
    let schedule = &schedules[0];
    assert!(schedule.rules.keys().copied().eq(["slow"]));
    assert_eq!(
        schedule.filter,
        "(!(test(=slow)) | (binary(fixture) & test(=slow)))"
    );
    let unit = inventory("slow", true, "matches");
    schedule.verify(&unit, "unit").unwrap();
    assert!(schedule
        .verify(&inventory("slow", true, "mismatch"), "unit")
        .is_err());
    assert!(Schedule::read(&config, "default").unwrap()[0]
        .verify(&unit, "default")
        .is_err());
}

#[test]
fn exact_schedules_in_different_binaries_are_checked_independently() {
    let config = toml::from_str(
        r#"
        [[profile.unit.overrides]]
        filter = 'package(=xtask) & test(=shared)'
        [[profile.unit.overrides]]
        filter = 'package(=yinz-runtime) & test(=shared)'
        [[profile.unit.overrides]]
        filter = 'test(=unique)'
    "#,
    )
    .unwrap();
    let batches = Schedule::read(&config, "unit").unwrap();
    assert_eq!(batches.len(), 2);
    assert!(batches[0].rules.contains_key("unique"));
    for (batch, package) in batches.iter().zip(["xtask", "yinz-runtime"]) {
        assert_eq!(batch.filter.matches("package(").count(), 1);
        let rule = format!("package(={package}) & test(=shared)");
        assert!(batch.filter.contains(&rule));
        for status in ["matches", "mismatch"] {
            let tests: Inventory = serde_json::from_value(serde_json::json!({
                "rust-suites": {
                    package: {"testcases": {
                        "shared": {"ignored": false, "filter-match": {"status": status}},
                        "unique": {"ignored": false, "filter-match": {"status": "matches"}}
                    }}
                }
            }))
            .unwrap();
            let result = batch.verify(&tests, "unit");
            if status == "matches" {
                result.unwrap();
            } else {
                let error = result.unwrap_err().to_string();
                assert!(error.contains(&rule), "{error}");
            }
        }
    }
}

#[test]
fn exact_schedules_require_separate_overrides_for_the_same_name() {
    let config = toml::from_str(
        r#"
        [[profile.unit.overrides]]
        filter = '(binary(=a) & test(=shared)) | (binary(=b) & test(=shared))'
    "#,
    )
    .unwrap();
    let error = Schedule::read(&config, "unit").err().unwrap().to_string();
    assert!(
        error.contains("shared") && error.contains("separate overrides"),
        "{error}"
    );
}

#[test]
fn exact_schedules_exclude_overlapping_alternatives() {
    let config = toml::from_str(
        r#"
        [[profile.unit.overrides]]
        filter = 'package(=p) & ((binary(=a) & test(=shared)) | (binary(=b) & test(/^(sha|foo)/)) + test(=other))'
        "#,
    ).unwrap();
    let batches = Schedule::read(&config, "unit").unwrap();
    assert_eq!(batches[0].filter,
        "(!(test(=shared)) | (package(=p) & binary(=a) & test(=shared))) & (!(test(=other)) | (package(=p) & test(=other)))");
    assert!(exact_branches("!test(=shared)").is_err());
}
