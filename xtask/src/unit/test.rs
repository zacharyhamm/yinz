use super::Selection;
use std::ffi::OsString;

fn selection(args: &[&str]) -> Selection {
    super::selection(&args.iter().map(OsString::from).collect::<Vec<_>>()).0
}

fn filtered(args: &[&str]) -> bool {
    super::selection(&args.iter().map(OsString::from).collect::<Vec<_>>()).1
}

fn packages(args: &[&str]) -> Selection {
    Selection::Packages(args.iter().map(OsString::from).collect())
}

fn workspace(args: &[&str]) -> Selection {
    Selection::Workspace(args.iter().map(OsString::from).collect())
}

#[test]
fn no_arguments_means_the_whole_workspace() {
    assert_eq!(selection(&[]), workspace(&[]));
}

#[test]
fn package_selectors_carry_over() {
    assert_eq!(
        selection(&["-p", "yinz-server"]),
        packages(&["-p", "yinz-server"])
    );
    assert_eq!(
        selection(&["--package=yinz-types"]),
        packages(&["--package=yinz-types"])
    );
    assert_eq!(
        selection(&["--exclude", "yinz-server", "-p", "yinz-types"]),
        packages(&["--exclude", "yinz-server", "-p", "yinz-types"])
    );
}

#[test]
fn an_exclude_alone_leaves_the_run_at_workspace_scope() {
    assert_eq!(
        selection(&["--exclude", "yinz-server"]),
        workspace(&["--exclude", "yinz-server"])
    );
}

#[test]
fn a_filterset_skips_the_doctest_pass() {
    assert!(filtered(&["-E", "test(x)"]));
    assert!(filtered(&["--filterset=test(x)"]));
    assert!(filtered(&["-p", "yinz-server", "-E", "test(x)"]));
}

#[test]
fn test_filters_preserve_package_scope_in_either_order() {
    for args in [
        vec!["-p", "yinz-server", "-E", "test(x)"],
        vec!["-E", "test(x)", "-p", "yinz-server"],
        vec!["some_test", "-p", "yinz-server"],
        vec!["-p", "yinz-server", "some_test"],
    ] {
        assert_eq!(selection(&args), packages(&["-p", "yinz-server"]));
        assert!(filtered(&args));
    }
}

#[test]
fn a_bare_filter_skips_the_doctest_pass() {
    assert!(filtered(&["-pyinz-screen", "some_test"]));
    assert!(!filtered(&["-pyinz-screen"]));
    assert!(filtered(&["some_test_name"]));
    assert!(filtered(&["--no-capture", "some_test_name"]));
    assert!(filtered(&["-j", "1", "some_test_name"]));
}

#[test]
fn output_and_concurrency_flags_do_not_narrow() {
    assert!(!filtered(&["--no-capture", "-j", "1", "-p", "yinz-types"]));
    assert_eq!(selection(&["--no-capture"]), workspace(&[]));
    assert_eq!(selection(&["-j", "1"]), workspace(&[]));
    assert_eq!(
        selection(&["--no-capture", "-j", "1", "-p", "yinz-types"]),
        packages(&["-p", "yinz-types"])
    );
}

#[test]
fn package_names_are_read_out_of_the_selectors() {
    assert_eq!(
        super::selected_package_names(
            &[
                "--exclude",
                "yinz-server",
                "-p",
                "yinz-types",
                "--package=yinz-tile"
            ]
            .iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
        ),
        ["yinz-types", "yinz-tile"]
    );
}

#[test]
fn a_value_of_an_unknown_flag_is_not_a_filter() {
    assert_eq!(
        selection(&["--future-nextest-flag", "value"]),
        workspace(&[])
    );
}

#[test]
fn sdk_runner_is_retained_for_every_consumer_including_filtered_protocol_runs() {
    for args in [
        &[][..],
        &["-p", "yinz"],
        &["-p", "yinz-plugin-host", "-p", "xtask"],
        &["-p", "yinz-plugin-protocol"],
        &[
            "--package=yinz-plugin-protocol",
            "--test",
            "v1_conformance",
            "-E",
            "test(sdk::)",
        ],
        &["-p", "xtask", "-p", "yinz-plugin-protocol"],
    ] {
        assert!(super::needs_sdk_runner(&selection(args)), "{args:?}");
    }
    for name in ["yinz-plugin-sdk", "xtask"] {
        assert!(!super::needs_sdk_runner(&selection(&["-p", name])));
    }
}

#[test]
fn discovery_and_package_runs_include_exactly_the_required_peer_features() {
    let features = "yinz-plugin-protocol/process-supervisor,yinz-plugin-protocol/test-support";
    assert!(super::gate_args().contains(&features));
    for args in [
        &["-pyinz-plugin-protocol"][..],
        &["--package=yinz-plugin-protocol@0.1.4"],
        &["--exclude", "yinz-tab"],
    ] {
        assert!(
            super::cargo_args(&selection(args)).contains(&features),
            "{args:?}"
        );
    }
    for args in [
        &["-pyinz-tab"][..],
        &["--exclude", "yinz-plugin-protocol"],
        &["--exclude=yinz-plugin-protocol"],
    ] {
        assert!(
            !super::cargo_args(&selection(args)).contains(&features),
            "{args:?}"
        );
    }
    assert_eq!(selection(&["-pyinz-tab"]), packages(&["-p", "yinz-tab"]));
    for (package, feature) in [
        ("yinz-builtins", "yinz-builtins/web-render"),
        (
            "yinz-native-terminal",
            "yinz-native-terminal/attachment-test-support",
        ),
    ] {
        assert!(super::gate_args().contains(&feature));
        let args = super::cargo_args(&selection(&["-p", package]));
        assert_eq!(args, ["--features", feature]);
        assert!(!super::cargo_args(&selection(&["--exclude", package])).contains(&feature));
    }
}

#[test]
fn package_patterns_select_fixtures_and_features_together() {
    for args in [
        &["-p", "yinz-plugin-proto*"][..],
        &["-pxtask", "--package=yinz-plugin-protoco[l]"],
        &["-pyinz-plugin-protoco?"],
        &["--package", "yinz-plugin-protocol@0.1.4"],
        &["-pyinz-plugin-protocol:0.1.6"],
        &["--package", "yinz-plugin-protocol:0.1.6"],
    ] {
        let scope = selection(args);
        assert!(super::needs_sdk_runner(&scope));
        assert!(super::cargo_args(&scope)
            .iter()
            .any(|arg| arg.contains("test-support")));
        assert!(!super::selects(&scope, "yinz-plugin-host"));
    }
    let excluded = selection(&["--exclude=yinz", "--exclude", "yinz-plugin-*"]);
    assert!(!super::needs_sdk_runner(&excluded));
    assert!(!super::selects(&excluded, "yinz-plugin-host"));
    assert!(super::selects(
        &selection(&["-p", "yinz-plugin-h*"]),
        "yinz-plugin-host"
    ));
    let sh = xshell::Shell::new().unwrap();
    assert!(!super::has_lib_target(&sh, &selection(&["-p", "xtas?"])));
    assert!(super::has_lib_target(
        &sh,
        &selection(&["-p", "yinz-plugin-proto*"])
    ));
}
