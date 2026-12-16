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

use super::steel::{self, ORDINARY, PRIVATE};
use serde_json::json;
use std::path::Path;

const POLICY: &str = include_str!("../../../.config/nextest.toml");

#[test]
fn steel_native_unit_reservations_cover_exact_roster() {
    steel::roster(POLICY).unwrap();
    let config: toml::Value = toml::from_str(POLICY).unwrap();
    assert_eq!(PRIVATE.len(), 24);
    assert_eq!(ORDINARY.len(), 9);
    let mut seen = std::collections::HashSet::new();
    for (i, names) in [PRIVATE, ORDINARY].iter().enumerate() {
        for name in *names {
            assert!(seen.insert(name));
            println!("package=yinz-steel kind=lib binary=yinz_steel test={name} ignored=default winner(all fields)=unit[{}] group={} threads-required=num-test-threads priority=100 slow-timeout=15s x 4 terminate=60s fail", i+1,if i==0{"steel-native"}else{"@global"});
        }
    }
    let rules = config["profile"]["unit"]["overrides"].as_array().unwrap();
    let other = &rules[2];
    assert_eq!(other["threads-required"].as_str(), Some("num-test-threads"));
    assert_eq!(other["priority"].as_integer(), Some(100));
    let filter = other["filter"].as_str().unwrap();
    assert!(!filter.contains("yinz-plugin-protocol"));
    let codecs = &rules[3];
    assert_eq!(codecs["filter"].as_str(), Some("package(=yinz-plugin-protocol) & test(/^(legacy_wire_tests|encode_tests|event_tests|reply_tests)::large_/)"));
    assert_eq!(codecs["test-group"].as_str(), Some("protocol-large"));
    assert_eq!(codecs["threads-required"].as_integer(), Some(1));
    assert_eq!(codecs["priority"].as_integer(), Some(90));
    assert_eq!(
        config["test-groups"]["protocol-large"]["max-threads"].as_integer(),
        Some(3)
    );
    for case in [
        "(package(=yinz-steel) & test(=worker::protocol::tests::describe_legacy_value_accounting))",
        "(package(=yinz-steel) & test(=worker::client::tests::describe_configuration_fit_and_unsent_over))",
        "(package(=yinz-steel) & test(=worker::tests::describe_evaluated_hooks_and_bridge_errors))",
        "(package(=yinz-steel) & test(=worker::tests::describe_pane_value_fit))",
        "(package(=yinz-steel) & test(=worker::tests::describe_pane_value_over))",
        "(package(=yinz-steel) & test(=worker::tests::describe_names_value_fit))",
        "(package(=yinz-steel) & test(=worker::tests::describe_names_value_over))",
        "(package(=yinz-steel) & test(=worker::tests::describe_malformed_names_error_frame))",
        "(package(=yinz-steel) & test(=worker::tests::describe_malformed_names_one_over))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::describe_independent_port_budgets))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::describe_pane_display_eligibility))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::describe_names_display_eligibility))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::describe_capture_failure_precedence))",
        "(package(=yinz-plugin-host) & test(=plugin_bridge::plugin_bridge_tests::pane_load_preserves_prior_configuration))",
        "(package(=yinz-plugin-host) & test(=plugin_bridge::plugin_bridge_tests::headless_load_preserves_prior_configuration))",
        "(package(=yinz-plugin-host) & test(=plugin_bridge::plugin_bridge_tests::loader_tests::describe_admitted_scalar_keeps_loader_cause))",
        "(package(=yinz-plugin-host) & test(=plugin_bridge::plugin_bridge_tests::loader_tests::describe_admitted_list_reaches_name_limit))",
        "(package(=yinz-plugin-host) & test(=plugin_bridge::plugin_bridge_tests::loader_tests::describe_pane_over_limit_keeps_captures))",
        "(package(=yinz-plugin-host) & test(=plugin_bridge::plugin_bridge_tests::loader_tests::describe_names_over_limit_keeps_captures))",
        "(package(=yinz-steel) & test(=worker::tests::worker_capture_limits_and_recovery))",
        "(package(=yinz-steel) & test(=worker::tests::worker_callback_port_budgets_and_recovery))",
        "(package(=yinz-steel) & test(=worker::tests::worker_render_and_log_fit_together))",
        "(package(=yinz-steel) & test(=worker::tests::worker_render_error_at_frame_limit_keeps_captures))",
        "(package(=yinz-steel) & test(=worker::tests::worker_render_error_over_frame_limit_keeps_fallback))",
        "(package(=yinz-steel) & test(=worker::tests::worker_render_direct_text_at_frame_limit_and_one_over))",
        "(package(=yinz-steel) & test(=worker::tests::worker_render_text_at_frame_limit_and_one_over))",
        "(package(=yinz-steel) & test(=worker::tests::worker_module_values_and_captures_fit_together))",
        "(package(=yinz-steel) & test(=worker::tests::worker_invoke_value_and_captures_fit_together))",
        "(package(=yinz-steel) & test(=worker::tests::worker_callback_error_and_captures_fit_together))",
        "(package(=yinz-steel) & test(=worker::tests::worker_result_prefix_preserves_owned_outcome))",
        "(package(=yinz-steel) & test(=worker::tests::worker_nested_invoke_preserves_captures))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::large_module_initialization_keeps_generation))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::steel_load_preserves_shared_display_budget))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::steel_update_preserves_output_limit))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::steel_load_preserves_grouped_output_limit))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::steel_output_limit_stops_batch))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::connected_repl_combined_overflow_recovers))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::connected_repl_preserves_legacy_replies))",
        "(package(=yinz-plugin-host) & test(=yinz_exports::plugin_log_tests::connected_repl_preserves_shared_log_budget))",
        "(package(=yinz-plugin-host) & test(=plugin_process::tests::repl_reply_at_ipc_limit_and_one_over))",
        "(package(=yinz-plugin-host) & test(=plugin_process::tests::git_probe_encoding_error_keeps_guest_chain))",
        "(package(=yinz-plugin-host) & test(=plugin_process::tests::data_fetch_encoding_error_keeps_guest_chain))",
        "(package(=yinz-plugin-host) & test(=plugin_process::tests::data_watch_encoding_error_preserves_registered_watch_and_guest_chain))",
        "(package(=yinz-plugin-host) & test(=plugin_process::tests::data_catalog_encoding_error_keeps_guest_chain))",
        "(package(=yinz) & test(=repl_oversized_reply_keeps_session))",
    ] {
        assert!(filter.contains(case), "missing full-pool rule for {case}");
    }
    for name in [
        "steel_command_helper_receives_eight_mib_in_each_output_stream",
        "steel_data_blobs_preserve_eight_mib_through_apply_fetch_and_watch",
        "steel_file_read_and_write_preserve_the_full_eight_mib_limit",
        "steel_large_png_survives_repeated_navigation_and_open_in_the_same_instance",
        "steel_web_helper_receives_the_full_sixty_four_mib_buffered_body",
    ] {
        assert!(filter.contains(&format!(
            "(package(=yinz-plugin-host) & test(=plugin_tests::steel_binary::{name}))"
        )));
    }
    assert_eq!(
        config["profile"]["unit"]["slow-timeout"]["period"].as_str(),
        Some("15s")
    );
    assert_eq!(
        config["profile"]["unit"]["slow-timeout"]["terminate-after"].as_integer(),
        Some(4)
    );
    assert!(rules.iter().all(|r| !r["filter"]
        .as_str()
        .unwrap()
        .contains("gate_runs_integration_and_aggregates_failures")));
}

#[test]
fn steel_native_unit_reservations_enforce_override_precedence() {
    let first = "[[profile.unit.overrides]]";
    for name in [PRIVATE[3], PRIVATE[7], PRIVATE[23], ORDINARY[0]] {
        for field in [
            "slow-timeout={period='1s',terminate-after=1}",
            "threads-required=1",
            "priority=0",
            "platform='cfg(unix)'\nslow-timeout={period='2s',terminate-after=1}",
        ] {
            let earlier = format!("{first}\nfilter='test(={name})'\n{field}\n");
            assert!(
                steel::roster(&POLICY.replacen(first, &format!("{earlier}{first}"), 1)).is_err()
            );
            for profile in ["unit", "default"] {
                steel::roster(&format!(
                    "{POLICY}\n{}",
                    earlier.replace("profile.unit", &format!("profile.{profile}"))
                ))
                .unwrap();
            }
        }
        for replacement in ["", "different"] {
            assert!(steel::roster(&POLICY.replace(name, replacement)).is_err());
        }
    }
    for (from, to) in [
        ("max-threads = 1", "max-threads = 2"),
        ("test-group = \"steel-native\"", "test-group = \"other\""),
        (
            "test-group = \"protocol-large\"",
            "test-group = \"steel-native\"",
        ),
        ("test-group = \"protocol-large\"", "test-group = \"other\""),
        ("package(=yinz-plugin-protocol)", "package(=yinz-steel)"),
        ("kind(lib)", "kind(test)"),
        (
            "threads-required = \"num-test-threads\"",
            "threads-required = 1",
        ),
        ("priority = 100", "priority = 1"),
        ("terminate-after = 4", "terminate-after = 1"),
        (
            "terminate-after = 4",
            "terminate-after = 4, on-timeout = 'pass'",
        ),
        ("[profile.unit]", "[profile.unit]\nglobal-timeout = '5s'"),
        ("[profile.default]", "[profile.default]\nsetup = 'unsafe'"),
    ] {
        let mutated = POLICY.replace(from, to);
        assert_ne!(mutated, POLICY);
        assert!(steel::roster(&mutated).is_err(), "{to}");
    }
    steel::roster(&POLICY.replace("period = \"30s\"", "period = \"1s\"")).unwrap();
}

#[test]
fn nextest_unit_admission_preserves_selection_and_rejects_overrides() {
    let sh = xshell::Shell::new().unwrap();
    let _stale = sh.push_env("YINZ_STEEL_CONFIG", "stale");
    let _stale_reason = sh.push_env("YINZ_STEEL_REFUSAL", "stale");
    let root = crate::project_root();
    let known = Some("cargo-nextest 0.9.148 (native)");
    let check = |root: &Path,
                 version: Option<&str>,
                 args: &[OsString],
                 keys: &[&str],
                 reason: Option<&str>| {
        let dir = tempfile::tempdir().unwrap();
        let cmd = xshell::cmd!(sh, "cargo nextest run --profile unit");
        let environment = steel::check_env(keys.iter().map(OsString::from));
        let (cmd, snapshot) = steel::configure(cmd, root, dir.path(), version, args, environment);
        let env = cmd.get_envs().collect::<std::collections::HashMap<_, _>>();
        let get = |key: &str| env[std::ffi::OsStr::new(key)].and_then(|v| v.to_str());
        let forwarded = cmd.get_args().map(OsString::from).collect::<Vec<_>>();
        assert!(forwarded.ends_with(args));
        if let Some(reason) = reason {
            let marker = if version.is_some() {
                "unqualified"
            } else {
                "fallback"
            };
            assert_eq!(get("YINZ_STEEL_UNIT"), Some(marker), "{args:?}");
            assert!(get("YINZ_STEEL_CONFIG").is_none());
            assert_eq!(forwarded.len(), 4 + args.len());
            let error = format!("{:#}", snapshot.unwrap_err());
            assert!(error.contains(reason), "{error}");
            assert_eq!(get("YINZ_STEEL_REFUSAL"), Some(error.as_str()));
        } else {
            let file = snapshot.unwrap();
            assert_eq!(get("YINZ_STEEL_UNIT"), Some("qualified"));
            assert!(get("YINZ_STEEL_REFUSAL").is_none());
            assert_eq!(file.to_str(), get("YINZ_STEEL_CONFIG"));
            assert!(file.metadata().unwrap().permissions().readonly());
            assert_eq!(std::fs::read_to_string(file).unwrap(), POLICY);
            assert_eq!(forwarded[4], "--config-file");
        }
    };
    let timed = steel::timed_args(PRIVATE[0]);
    check(&root, known, &[], &[], None);
    check(&root, known, &timed, &["NEXTEST_TEST_THREADS"], None);
    check(&root, None, &[], &[], Some("Cargo fallback"));
    check(&root, Some(""), &[], &[], Some("cargo-nextest 0.9.148"));
    check(
        &root,
        Some("cargo-nextest 0.9.99"),
        &[],
        &[],
        Some("0.9.99"),
    );
    check(
        tempfile::tempdir().unwrap().path(),
        known,
        &[],
        &[],
        Some("canonical workspace root"),
    );
    for options in [
        "--no-input-handler",
        "--retries 1",
        "--config-file other",
        "--tool-config-file=a:b",
        "--user-config-file=/tmp/user",
        "--profile fast",
        "-Pfast",
        "-P fast",
        "--config=x",
        "--target other",
        "--workspace-remap=x",
        "--target-dir other",
        "--archive-file a",
        "--cargo-metadata x",
        "--binaries-metadata x",
        "--debugger lldb",
        "--tracer foo",
        "--global-timeout 2s",
        "--max-fail 1",
        "-- --exact",
        "--terminate-immediately",
    ] {
        check(
            &root,
            known,
            &options
                .split_whitespace()
                .map(OsString::from)
                .collect::<Vec<_>>(),
            &[],
            Some(options.split([' ', '=']).next().unwrap()),
        );
    }
    for key in [
        "NEXTEST_PROFILE",
        "NEXTEST_USER_CONFIG_FILE",
        "NEXTEST_RETRIES",
        "NEXTEST_GLOBAL_TIMEOUT",
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
        "CARGO_BUILD_TARGET",
    ] {
        check(&root, known, &timed, &[key], Some(&format!("unset {key}")));
    }
}

#[test]
fn steel_admission_names_conflicting_cargo_config() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(".cargo");
    std::fs::create_dir(&dir).unwrap();
    let file = dir.join("config.toml");
    for (setting, expected) in [
        ("include = ['private-value']", "include"),
        ("env.EXAMPLE = 'private-value'", "env"),
        ("alias.nextest = 'private-value'", "alias.nextest"),
        ("build.target = 'private-value'", "build.target"),
        ("build.build-dir = 'private-value'", "build.build-dir"),
        ("build.target-dir = 'private-value'", "build.target-dir"),
        (
            "target.native.runner = 'private-value'",
            "target.\"native\".runner",
        ),
        ("env = [private-value", "invalid TOML"),
    ] {
        std::fs::write(&file, setting).unwrap();
        let reason = steel::native_config(root.path()).unwrap_err().to_string();
        assert!(reason.contains(expected), "{reason}");
        assert!(reason.contains(&format!("{file:?}")), "{reason}");
        assert!(!reason.contains("private-value"));
    }
}

#[test]
fn steel_native_verdict_requires_phase_and_runner_timings() {
    let path = Path::new("/test/unit.toml");
    let run = "12345678-1234-1234-1234-123456789abc";
    let case = PRIVATE[3];
    let phases = json!({"ready":1,"enrolled":2,"published":3,"opened":4,"host":5,"pending":6,"close":7,"terminal":8,"reaped":9,"release":10,"exit_error":11,"joined":12});
    let row = json!({"phases":phases,"pid":123,"owner":"Process","wait":"WNOHANG:36","helpers":"joined","echild":true});
    let record = json!({"case":case,"run":run,"group":"steel-native","config":path,"image":[1,2,0],"ns":1_000_300_000,"rows":[row]});
    let log = |record: &serde_json::Value, seconds: &str| {
        let case = record["case"].as_str().unwrap();
        format!("Nextest run ID {run} with nextest profile: unit\nStarting 1 test across 1 binary\nPASS [  {seconds}s] yinz-steel {case}\nSTEEL531 {record}\nSummary [  1.000s] 1 test run: 1 passed")
    };
    let good = log(&record, "1.000");
    steel::verdict(&good, case, path).unwrap();
    for invalid in [
        String::new(),
        good.replace("STEEL531", ""),
        format!("{good}\n{good}"),
        good.replace("run ID 1", "run ID 2"),
        good[..good.len() - 12].to_owned(),
        log(&record, "0.997"),
        log(&record, "7.001"),
        log(&record, "60.000"),
    ] {
        assert!(steel::verdict(&invalid, case, path).is_err());
    }
    for (key, value) in [
        ("pending", json!(null)),
        ("close", json!(36_000_000_000u64)),
        ("release", json!(8)),
        ("host", json!(9)),
        ("joined", json!(null)),
    ] {
        let mut bad = record.clone();
        bad["rows"][0]["phases"][key] = value;
        assert!(steel::verdict(&log(&bad, "1.100"), case, path).is_err());
    }
    let mut late = record.clone();
    late["ns"] = json!(54_000_000_001u64);
    assert!(steel::verdict(&log(&late, "54.500"), case, path).is_err());
    let mut main = record;
    main["case"] = json!(ORDINARY[0]);
    main["group"] = json!("@global");
    main["rows"][0] = json!({"pid":42,"phases":{"ready":1,"echo":2,"callback":3,"bytes9437184":4,"reuse":5,"cleanup":6}});
    assert!(steel::verdict(&log(&main, "1.001"), ORDINARY[0], path).is_err());
    main["rows"][0]["generation"] = json!("/test/worker/yinz");
    steel::verdict(&log(&main, "1.001"), ORDINARY[0], path).unwrap();
}

// One concrete schedule per case, independent of the verifier's event graph.
// Ties are intentional. Sequence must still establish all causal edges.
fn startup_record(i: usize) -> serde_json::Value {
    let case = PRIVATE[i + 7];
    let mut events = vec!["armed", "caller_park", "spawn", "pending"];
    let mut grants = vec![];
    let pre = if matches!(i, 0 | 5) { 6 } else { 10 };
    let s = 1_000_000_000u64;
    let make_grant = |stage: u64, bytes: u64, issued: bool| {
        let frame = json!([
            7,
            42,
            21,
            if stage == 1 { 21 } else { 42 },
            100 + pre * s,
            stage,
            9,
            0
        ]);
        let accepted = bytes == 64;
        let at = u8::from(issued);
        json!({"frame":frame,"decoded":accepted.then_some(&frame),"action":accepted.then_some(1),
            "write":[at,at,bytes,accepted],"read":[1,bytes,accepted,issued]})
    };
    if i == 0 {
        events.push("expired");
    } else {
        if i == 11 {
            events.push("reader_closed");
        }
        events.extend([
            "witness64",
            if i == 6 {
                "publication63"
            } else {
                "publication64"
            },
            "park1",
        ]);
        if matches!(i, 1 | 6) {
            events.push("cancel");
        }
        events.push("issue1");
        if i == 3 {
            events.push("cancel");
        }
        events.extend(["close1", "release1", "read1", "decision1"]);
        let n = match i {
            1 | 6 => 0,
            8 => 63,
            _ => 64,
        };
        grants.push(make_grant(1, n, true));
        if n == 64 {
            events.extend(["leader", if i == 7 { "ack63" } else { "ack64" }, "park2"]);
            if matches!(i, 2 | 7) {
                events.push("cancel");
            }
            if i == 5 {
                events.extend(["withheld", "release2", "read2", "expired"]);
            } else {
                events.push("issue2");
                if i == 4 {
                    events.push("cancel");
                }
                events.extend(["close2", "release2", "read2", "decision2"]);
            }
            let n = match i {
                2 | 3 | 5 | 7 => 0,
                9 => 63,
                _ => 64,
            };
            grants.push(make_grant(2, n, i != 5));
            if n == 64 {
                events.push("exec");
            }
        }
    }
    if i == 16 {
        events.extend([
            "cancel",
            "sent",
            "controller_exit",
            "controller_join",
            "completion",
        ]);
    }
    let end = if pre == 6 { 6 * s } else { 2 };
    events.push("compared");
    let child = matches!(i, 4 | 12 | 13 | 15 | 16);
    let result = match i {
        0 | 5 => "ETIMEDOUT",
        1 | 2 | 3 | 6 | 7 => "ECANCELED",
        8 | 9 => "EPROTO",
        10 | 11 | 14 => "ENOENT",
        12 => "deadline",
        13 => "unpublished",
        _ => "cancelled",
    };
    let mut challenge = json!(null);
    let mut unwind = json!(null);
    let wait = if child {
        challenge = json!([8, [8, 1, 2, 0, 1, 2, i, 42, 21, 42, 1, 556]]);
        events.extend(["owned", "challenge"]);
        let (cause, cached) = match i {
            12 => {
                events.extend(["receive", "evaluate", "ready_park", "empty"]);
                ("Deadline", 2)
            },
            13 => {
                events.push("panic");
                ("Drop", 0)
            },
            _ => {
                if i == 15 {
                    events.extend([
                        "owner_park",
                        "cancel",
                        "sent",
                        "inject",
                        "abort",
                        "abort_owner",
                        "abort_caller",
                        "caller_wake",
                        "received",
                        result,
                        "caller_exit",
                        "owner_wake",
                    ]);
                    unwind = json!([10, 10, 0]);
                }
                events.push("denied");
                ("Terminate", 1)
            },
        };
        events.push("disposed");
        json!({"owner":"Process","thread":"ThreadId(5)","cause":cause,"cached":cached,"pid":42,"flags":0,"result":42,"status":9,"selector":-42,"group":0,"direct":"ok","echild":true,"at":if i==12{30*s+2}else{end}})
    } else {
        events.push("refusal");
        json!({"owner":"std","thread":"ThreadId(5)","pid":42,"flags":0,"result":42,"status":256,"at":end,"echild":true})
    };
    events.extend(["result", "owner_exit"]);
    if !events.contains(&"cancel") {
        events.push("cancel");
    }
    if !events.contains(&"sent") {
        events.push("sent");
    }
    if i != 16 {
        events.extend(["controller_exit", "controller_join"]);
    }
    events.push("owner_join");
    if i != 15 {
        events.extend([
            "release_caller",
            "caller_open",
            "received",
            result,
            "caller_exit",
        ]);
    }
    events.push("caller_join");
    if i == 15 {
        events.push("recovered");
    }
    let mut time = 1;
    let timeline = events
        .iter()
        .enumerate()
        .map(|(index, &name)| {
            if matches!(name, "compared" | "expired") {
                time = end;
            }
            if name == "empty" {
                time = 30 * s + 2;
            }
            json!([index, name, time])
        })
        .collect::<Vec<_>>();
    let limits = if i == 12 {
        [10, 15, 42, 45, 48]
    } else {
        [pre, 15, 15, 20, 25]
    };
    json!({"case":case,"config":"/test/unit.toml","run":"12345678-1234-1234-1234-123456789abc",
        "group":"steel-native","image":[1,2,0],"inode":[1,2],"origin":100,"nonce":7,
        "pid":42,"parent":21,"inherited":21,"events":timeline,"limits":limits.map(|n|n*s),
        "launch_end":end,"owner_thread":"ThreadId(5)","grants":grants,"wait":wait,"challenge":challenge,"report":[9,9],
        "unwind":unwind,"evaluator":i==12,"handoff":false,"expected":result,"result":result,
        "ns":if i==12{31*s}else if pre==6{7*s}else{s}})
}

#[test]
fn steel_startup_verdict_checks_each_case_and_limits() {
    for (i, &case) in PRIVATE[7..].iter().enumerate() {
        let path = Path::new("/test/unit.toml");
        let record = startup_record(i);
        let seconds = record["ns"].as_u64().unwrap() / 1_000_000_000;
        let log = |r: &serde_json::Value, elapsed: &str| {
            format!(
            "Nextest run ID 12345678-1234-1234-1234-123456789abc with nextest profile: unit\nStarting 1 test across 1 binary\nPASS [ {elapsed}s] yinz-steel {case}\nSTEEL556 {r}\nSummary [ 1.000s] 1 test run: 1 passed")
        };
        let check = |s: &str| steel::verdict(s, case, path);
        let time = format!("{seconds}.000");
        let good = log(&record, &time);
        check(&good).unwrap();
        let mut delayed = record.clone();
        let (elapsed, periods) = if i == 12 {
            ("31.005", 2)
        } else {
            let events = delayed["events"].as_array_mut().unwrap();
            events.last_mut().unwrap()[2] = json!(15_999_000_000u64);
            delayed["ns"] = json!(16_000_000_000u64);
            assert!(check(&format!("{good} (1 slow)")).is_err());
            ("16.005", 1)
        };
        let notices = (1..=periods)
            .map(|n| format!("SLOW [> {}.000s] yinz-steel {case}\n", 15 * n))
            .collect::<String>();
        let slow = log(&delayed, elapsed)
            .replace("1 binary", "1 binary (346 tests skipped)")
            .replace("PASS [", &format!("{notices}PASS ["))
            .replace("Summary [ 1.000s]", &format!("Summary [ {elapsed}s]"))
            + " (1 slow), 346 skipped";
        check(&slow).unwrap();
        assert!(check(&slow.replace("(1 slow)", "(2 slow)")).is_err());
        assert!(check(&slow.replace("(1 slow)", "(1 slow) (1 slow)")).is_err());
        assert!(check(&slow.replace("346 skipped", "345 skipped")).is_err());
        check(&log(&record, &format!("{}.999", seconds - 1))).unwrap();
        check(&log(&record, &format!("{}.999", seconds + 5))).unwrap();
        for bad in [
            log(&record, &format!("{}.998", seconds - 1)),
            log(&record, &format!("{}.000", seconds + 6)),
            log(&record, "59.999"),
            log(&record, "1.00"),
            good.replace("PASS [", "RETRY 1\nPASS ["),
            good.replace("Starting 1", "Starting 0"),
            good.replace("STEEL556", "STEEL531"),
            good.replace("STEEL556 {", "STEEL556 { "),
            good.replace("STEEL556 {", "STEEL556 {\"pid\":42,"),
            format!("{good}\nSTEEL531 {{}}"),
            format!("{good}\nSTEEL556 {record}"),
            good.replace("Summary", "PASS [ 1.000s] other\nSummary"),
        ] {
            assert!(check(&bad).is_err(), "{case} {bad}");
        }
        let reject = |r: &serde_json::Value| assert!(check(&log(r, &time)).is_err(), "{case} {r}");
        if matches!(i, 1 | 2) {
            // Leave space between the denial and its log event. Moving
            // cancellation alone must fail even with the same event order.
            let mut denial = record.clone();
            let events = denial["events"].as_array_mut().unwrap();
            let cancel = events.iter().position(|e| e[1] == "cancel").unwrap();
            for event in &mut events[cancel + 1..] {
                event[2] = json!(2);
            }
            denial["grants"][i - 1]["read"][0] = json!(2);
            check(&log(&denial, &time)).unwrap();
            denial["events"][cancel][2] = json!(2);
            reject(&denial);
            // Even a denial that ends at cancellation started too soon.
            denial["grants"][i - 1]["write"][1] = json!(2);
            reject(&denial);
        }
        for key in record.as_object().unwrap().keys() {
            let mut bad = record.clone();
            bad.as_object_mut().unwrap().remove(key);
            reject(&bad);
        }
        for k in 0..5 {
            let mut bad = record.clone();
            bad["limits"][k] = json!(bad["limits"][k].as_u64().unwrap() + 1);
            reject(&bad);
        }
        for (key, v) in [
            ("pid", json!(0)),
            ("parent", json!(42)),
            ("image", json!([0, 0, 0])),
            ("nonce", json!(0)),
            ("group", json!("@global")),
            ("result", json!("Ready")),
            ("handoff", json!(true)),
            ("case", json!("wrong")),
            ("report", json!([9, 10])),
            ("unwind", json!([9, 10, 0])),
            ("launch_end", json!(15_000_000_001u64)),
        ] {
            let mut bad = record.clone();
            bad[key] = v;
            reject(&bad);
        }
        for key in [
            "pid", "owner", "thread", "flags", "status", "at", "result", "echild",
        ] {
            let mut bad = record.clone();
            bad["wait"][key] = json!(null);
            reject(&bad);
        }
        for j in 0..record["grants"].as_array().unwrap().len() {
            for key in ["frame", "decoded", "action", "read", "write"] {
                let mut bad = record.clone();
                bad["grants"][j].as_object_mut().unwrap().remove(key);
                reject(&bad);
            }
            for (key, k) in [
                ("write", 2),
                ("read", 0),
                ("read", 1),
                ("read", 2),
                ("frame", 5),
            ] {
                let mut bad = record.clone();
                bad["grants"][j][key][k] = json!(99);
                reject(&bad);
            }
        }
        let events = record["events"].as_array().unwrap();
        for (j, event) in events.iter().enumerate() {
            let mut bad = record.clone();
            bad["events"][j][1] = json!("extra_release");
            reject(&bad);
            let mut bad = record.clone();
            bad["events"][j][2] = json!(49_000_000_000u64);
            reject(&bad);
            if event[1] == "cancel"
                || event[1] == "owner_join"
                || event[1] == "read1"
                || event[1] == "read2"
            {
                let mut bad = record.clone();
                let prev = if event[1] == "owner_join" {
                    0
                } else if events[j - 1][1] == "owner_exit" {
                    j - 2
                } else {
                    j - 1
                };
                bad["events"][j][1] = events[prev][1].clone();
                bad["events"][prev][1] = event[1].clone();
                reject(&bad);
            }
        }
    }
}

#[test]
fn sdk_runner_opt_in() {
    let args = [
        "-p",
        "yinz-plugin-protocol",
        "--features",
        "process-supervisor,test-support",
        "--test",
        "v1_conformance",
        "-j",
        "1",
        "--no-tests",
        "fail",
    ];
    let mut sdk = args.to_vec();
    sdk.extend([
        "--run-ignored",
        "only",
        "--retries",
        "0",
        "--status-level",
        "pass",
        "-E",
        "test(=sdk::sdk_v1_lifecycle_one_host_call)",
    ]);
    assert!(filtered(&sdk));
    assert_eq!(selection(&sdk), selection(&args));
    assert!(super::sdk_runner_opt_in(&selection(&sdk), Some("1".into())));
    assert!(!super::sdk_runner_opt_in(&selection(&args), None));
    for other in [&[][..], &["-p", "yinz-plugin-sdk"][..]] {
        assert!(!super::sdk_runner_opt_in(
            &selection(other),
            Some("1".into())
        ));
    }
}

#[test]
fn sdk_runner_for_manifest_host() {
    for args in [
        &[][..],
        &["-p", "yinz-plugin-host"],
        &["-p", "yinz-plugin-host", "-p", "xtask"],
    ] {
        assert!(super::needs_sdk_runner(&selection(args), None));
    }
    assert!(!super::needs_sdk_runner(
        &selection(&["-p", "yinz-plugin-sdk"]),
        None
    ));
}
