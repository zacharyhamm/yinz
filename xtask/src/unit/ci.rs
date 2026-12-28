use super::*;

#[test]
fn linux_artifacts_match_the_host_architecture_on_linux_and_macos() {
    for (arch, expected) in [
        ("x86_64", "x86_64-unknown-linux-gnu/release/yinz"),
        ("aarch64", "aarch64-unknown-linux-gnu/release/yinz"),
    ] {
        let binary = Path::new(linux_target(arch).unwrap()).join("release/yinz");
        assert_eq!(binary, Path::new(expected));
        assert!(binary.is_relative());
    }
    assert!(linux_target("riscv64").is_err());
}

#[test]
fn phase_markers_use_the_format_the_issue_lifecycle_parses() {
    assert_eq!(phase_marker("lint", true), ">> ci phase lint: passed");
    assert_eq!(
        phase_marker("format --check", false),
        ">> ci phase format --check: failed"
    );
    let mut failed = Vec::new();
    record_phase(&mut failed, "lint", true);
    record_phase(&mut failed, "test", false);
    assert_eq!(failed, ["test"]);
}

#[test]
fn docker_suites_require_a_nonempty_selection_with_the_right_fixture() {
    let e2e = |name: &str| name.starts_with("tests::e2e::");
    assert!(check_listing("0 tests, 0 benchmarks", e2e, &[]).is_err());
    assert!(check_listing("tests::e2e::x: benchmark", e2e, &[]).is_err());
    assert!(check_listing("tests::e2e::x: test\nworker: test", e2e, &[]).is_err());
    assert!(check_listing("tests::e2e::x: test\n\n1 test, 0 benchmarks", e2e, &["x"]).is_ok());
    assert!(check_listing("tests::e2e::x: test", e2e, &["x", "y"]).is_err());
}

#[test]
fn previous_release_uses_the_production_executable_after_cargo_rebuilds_it() {
    let sh = Shell::new().unwrap();
    let run = crate::test_run::TestRun::new().unwrap();
    let target = tempfile::tempdir().unwrap();
    let production = target.path().join("release/yinz");
    std::fs::create_dir(target.path().join("release")).unwrap();
    std::fs::copy("/usr/bin/true", &production).unwrap();
    // The outer test runner may already have an executable in this variable.
    let _outer = sh.push_env("YINZ_TEST_WORKER_GENERATION", &production);
    let _generation = retain_release(&sh, &run, target.path()).unwrap();
    std::fs::write(production, b"cargo test replacement").unwrap();
    let retained = sh.var_os("YINZ_TEST_WORKER_GENERATION").unwrap();
    assert!(std::process::Command::new(retained)
        .status()
        .unwrap()
        .success());
}
