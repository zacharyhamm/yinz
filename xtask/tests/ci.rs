#![forbid(unsafe_code)]

use std::{env, fs, process::Command};
use yinz_test_support::write_warm_script;

#[test]
fn gate_runs_integration_and_aggregates_failures() {
    let root = tempfile::tempdir().unwrap();
    let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    fs::create_dir_all(root.path().join("target/debug")).unwrap();
    fs::create_dir_all(root.path().join("example-plugins")).unwrap();
    fs::create_dir_all(root.path().join("yinz-builtins/assets/plugins/web/static")).unwrap();
    fs::write(
        root.path().join("example-plugins/main.scm"),
        "(define value 1)\n",
    )
    .unwrap();
    let binary = root.path().join("target/debug/yinz");
    write_warm_script(&binary, r#"printf '%s\n' "$*" >> "$GATE_LOG""#);
    // The fake yinz logs plugin commands, so it is a script that binutils cannot strip.
    write_warm_script(
        &root.path().join("strip"),
        r#"
[ "$1" = --strip-all ] && [ "$2" = -o ] && cp "$4" "$3" || exit 1
echo 'worker stripped' >> "$GATE_LOG"
"#,
    );
    // Keep the host's python3 and deno out of the missing-tools case.
    for name in ["cp", "cat", "protoc", "rustfmt", "cargo-clippy"] {
        std::os::unix::fs::symlink(which::which(name).unwrap(), root.path().join(name)).unwrap();
    }
    fs::create_dir(root.path().join("extensions")).unwrap();
    let tools = root.path().join("tools");
    fs::create_dir(&tools).unwrap();
    write_warm_script(
        &tools.join("python3"),
        r#"
if [ "$1" = --version ]; then
  [ "$GATE_TOOLS" = old-python ] && echo 'Python 3.10.1' || echo 'Python 3.12.0'
  exit 0
fi
[ "$PWD" -ef "$GATE_ROOT" ] && [ "$1 $2 $3" = '-B -m scripts.check_tool_tests' ] || exit 1
echo "python $4" >> "$GATE_LOG"
case "$4" in
  python) [ "$#" = 4 ] && [ "$GATE_TOOLS" != python ] ;;
  deno) [ "$(cat "$5")" = fresh ] && [ "$GATE_TOOLS" != inventory ] ;;
  *) exit 1 ;;
esac
"#,
    );
    write_warm_script(
        &tools.join("deno"),
        r#"
if [ "$1" = --version ]; then
  [ "$GATE_TOOLS" = old-deno ] && echo 'deno 2.8.0' || echo 'deno 2.9.9'
  exit 0
fi
[ "$PWD" -ef "$GATE_ROOT/extensions" ] && [ "$1" = task ] || exit 1
echo "deno $2" >> "$GATE_LOG"
if [ "$2" = test ]; then
  report=${3#--junit-path=}
  [ "$report" != "$3" ] && [ ! -e "$report" ] || exit 1
  [ "$GATE_TOOLS" = no-report ] || echo fresh > "$report" || exit 1
fi
[ "$GATE_TOOLS" != "$2" ]
"#,
    );
    fs::create_dir_all(root.path().join(".config")).unwrap();
    fs::write(
        root.path().join(".config/regressions.toml"),
        "[cases]\nexample = ['unit_guard', 'app_guard']",
    )
    .unwrap();
    fs::write(root.path().join(".config/nextest.toml"), "").unwrap();
    for (src, package) in [
        ("yinz-ipc/src/client_server_contract", "client_fixture"),
        ("yinz-ipc/src/nested_session_contract", "nested_fixture"),
    ] {
        let src = root.path().join(src);
        fs::create_dir_all(&src).unwrap();
        fs::write(
            src.join("fixture.proto"),
            format!(r#"syntax = "proto3"; package {package}; message Message {{}}"#),
        )
        .unwrap();
    }
    assert!(Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("proto")
        .env("CARGO_MANIFEST_DIR", root.path().join("xtask"))
        .status()
        .unwrap()
        .success());
    // The gate starts with the real dependency policy, which requires the crates it names to
    // exist: give it this checkout's members, without the edges metadata.rs's own tests cover.
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(checkout.join("Cargo.toml"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut members: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    for package in members["packages"].as_array_mut().unwrap() {
        package["dependencies"] = serde_json::json!([]);
    }
    let metadata = root.path().join("metadata.json");
    fs::write(&metadata, members.to_string()).unwrap();
    let cargo = root.path().join("cargo-stub");
    write_warm_script(
        &cargo,
        r#"
printf '%s|%s\n' "$NEXTEST_TEST_THREADS" "$*" >> "$GATE_LOG"
case "$*" in
  'nextest run '*|'test '*)
    [ "$INSTA_UPDATE" = no ] && [ "$INSTA_FORCE_PASS" = 0 ] &&
      [ "$INSTA_PENDING_DIR" = "$TMPDIR/insta-pending" ] &&
      [ -z "${INSTA_CARGO_INSTA+x}${INSTA_SNAPSHOT_REFERENCES_FILE+x}${INSTA_WARNINGS_FILE+x}" ] &&
      [ -z "${INSTA_FORCE_UPDATE+x}${INSTA_FORCE_UPDATE_SNAPSHOTS+x}${UPDATE_EXPECT+x}" ] ||
      { echo 'CI inherited snapshot updates' >&2; exit 90; } ;;
esac
case "$*" in
  'metadata '*) cat "$GATE_METADATA" ;;
  'tree --locked -p yinz-tile --edges '*) echo 'yinz-tile v0.1.0' ;;
  'tree --locked -p yinz-tile-markdown --edges '*)
    echo 'yinz-tile-markdown v0.1.0'
    if [ "$GATE_GRAPH_FAILURE" = 1 ]; then
      echo 'fixture could not resolve Markdown dependencies' >&2
      exit 17
    fi ;;
  'tree -q -p yinz -e '*) [ "$GATE_FAILURE" = 1 ] && echo 'nix v0.30.1 [ioctl]' || echo 'nix v0.30.1 []' ;;
  'tree -q -p yinz-integration-tests '*) echo 'nix v0.30.1 []' ;;
  'build --locked --offline -p yinz-plugin-protocol --bin v1_runner --features test-support')
    cp /usr/bin/true target/debug/v1_runner || exit 1 ;;
  'build --locked --offline -p yinz-plugin-sdk --bin sdk_runner --features test-support,ui')
    cp /usr/bin/true target/debug/sdk_runner || exit 1 ;;
  'nextest list --profile unit '*)
    [ "$GATE_NO_NEXTEST" = 0 ] || exit 1
    echo '{"rust-suites":{"unit":{"testcases":{"unit_guard":{"ignored":false,"filter-match":{"status":"matches"}}}}}}' ;;
  'nextest list -p yinz-integration-tests '*)
    echo '{"rust-suites":{"app":{"testcases":{"app_guard":{"ignored":false,"filter-match":{"status":"matches"}}}}}}' ;;
  'nextest run --profile unit'*|'test --no-fail-fast'*|'test --doc'*)
    [ -d "$YINZ_TEST_MEMORY_DIR" ] || exit 91
    [ "$YINZ_TEST_V1_RUNNER" = "$YINZ_TEST_CACHE_ROOT/worker/v1_runner" ] &&
      [ -x "$YINZ_TEST_V1_RUNNER" ] || exit 96
    [ "$YINZ_TEST_SDK_RUNNER" = "$YINZ_TEST_CACHE_ROOT/worker/sdk_runner" ] &&
      [ -f "$YINZ_TEST_SDK_RUNNER" ] && [ -x "$YINZ_TEST_SDK_RUNNER" ] || exit 94
    echo 'sdk runner validated' >> "$GATE_LOG"
    [ "$YINZ_SOCKET_DIR" = "$YINZ_TEST_CACHE_ROOT/sockets" ] || exit 99
    exit "$GATE_FAILURE" ;;
  'build --locked --offline -p rust-plugin-examples --bins')
    for name in marker-project agent-stack busy-agent-guard status-publisher status-renderer palette-table notification-policy agent-waiting forms custom-web; do
      cp /usr/bin/true "target/debug/$name" || exit 1
    done ;;
  'build --locked -p rust-clock --bin rust-clock')
    cp /usr/bin/true target/debug/rust-clock || exit 1 ;;
  'nextest run -p yinz-integration-tests'*|'test -p yinz-integration-tests'*)
    [ "$YINZ_TEST_RUST_CLOCK" = "$YINZ_TEST_CACHE_ROOT/worker/rust-clock" ] &&
      [ -f "$YINZ_TEST_RUST_CLOCK" ] && [ -x "$YINZ_TEST_RUST_CLOCK" ] || exit 95
    echo 'clock validated' >> "$GATE_LOG"
    [ "$YINZ_TEST_SDK_RUNNER" = "$YINZ_TEST_CACHE_ROOT/worker/sdk_runner" ] &&
      [ -f "$YINZ_TEST_SDK_RUNNER" ] && [ -x "$YINZ_TEST_SDK_RUNNER" ] || exit 94
    [ "$YINZ_TEST_EXAMPLES" = "$YINZ_TEST_CACHE_ROOT/worker/examples" ] || exit 93
    for name in marker-project agent-stack busy-agent-guard status-publisher status-renderer palette-table notification-policy agent-waiting forms custom-web; do
      [ -f "$YINZ_TEST_EXAMPLES/$name" ] && [ -x "$YINZ_TEST_EXAMPLES/$name" ] || exit 92
    done
    echo 'integration sdk validated' >> "$GATE_LOG"
    exit "$GATE_FAILURE" ;;
  'fmt '*|'clippy '*|'nextest run '*) exit "$GATE_FAILURE" ;;
  'nextest --version') exit "$GATE_NO_NEXTEST" ;;
esac
exit 0
"#,
    );
    for (failure, no_nextest, graph_failure, tool_failure) in [
        ("0", "0", "0", ""),
        ("1", "0", "0", ""),
        ("0", "1", "0", ""),
        ("0", "0", "1", ""),
        ("0", "0", "0", "python"),
        ("0", "0", "0", "lint"),
        ("0", "0", "0", "no-report"),
        ("0", "0", "0", "inventory"),
        ("0", "0", "0", "old-python"),
        ("0", "0", "0", "old-deno"),
        ("0", "0", "0", "missing"),
    ] {
        let path = if tool_failure == "missing" {
            root.path().as_os_str().to_owned()
        } else {
            env::join_paths([root.path(), &tools]).unwrap()
        };
        let log = root.path().join("calls");
        fs::write(&log, "").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(["ci", "check"])
            .env("PATH", &path)
            .env("CARGO", &cargo)
            .env("CARGO_MANIFEST_DIR", root.path().join("xtask"))
            .env("NEXTEST_TEST_THREADS", "3")
            .env("YINZ_TEST_MEMORY_DIR", root.path().join("stale-lease"))
            .env("INSTA_UPDATE", "always")
            .env("INSTA_FORCE_PASS", "1")
            .env("INSTA_FORCE_UPDATE", "1")
            .env("INSTA_FORCE_UPDATE_SNAPSHOTS", "1")
            .env("INSTA_PENDING_DIR", root.path().join("user-pending"))
            .env("INSTA_CARGO_INSTA", "1")
            .env(
                "INSTA_SNAPSHOT_REFERENCES_FILE",
                root.path().join("references"),
            )
            .env("INSTA_WARNINGS_FILE", root.path().join("warnings"))
            .env("UPDATE_EXPECT", "")
            .env("GATE_LOG", &log)
            .env("GATE_ROOT", root.path())
            .env("GATE_TOOLS", tool_failure)
            .env("GATE_METADATA", &metadata)
            .env("GATE_FAILURE", failure)
            .env("GATE_NO_NEXTEST", no_nextest)
            .env("GATE_GRAPH_FAILURE", graph_failure)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.success(),
            failure == "0" && graph_failure == "0" && no_nextest == "0" && tool_failure.is_empty(),
            "{tool_failure}: {stdout}\n{stderr}"
        );
        let calls = fs::read_to_string(log).unwrap();
        let no_python = matches!(tool_failure, "old-python" | "missing");
        let no_deno = matches!(tool_failure, "old-deno" | "missing");
        for (phase, failed) in [
            ("python", no_python || tool_failure == "python"),
            ("deno", !matches!(tool_failure, "" | "python")),
            ("integration-test", failure == "1"),
        ] {
            let status = if failed { "failed" } else { "passed" };
            assert!(
                stdout.contains(&format!(">> ci phase {phase}: {status}")),
                "{tool_failure}: {stdout}\n{stderr}"
            );
        }
        if no_python {
            assert!(stderr.contains("Install python3 3.12"), "{stderr}");
        } else {
            assert!(calls.contains("python python\n"), "{calls}");
        }
        if no_deno {
            assert!(stderr.contains("Install deno 2.9"), "{stderr}");
        } else {
            assert!(
                calls.contains("deno check\ndeno lint\ndeno fmt\ndeno test\n"),
                "{calls}"
            );
            if !no_python && tool_failure != "lint" {
                assert!(calls.contains("python deno\n"), "{calls}");
            }
        }
        assert_eq!(
            calls.matches("worker stripped").count(),
            usize::from(cfg!(target_os = "linux")),
            "{calls}"
        );
        let mut remaining = calls.as_str();
        for marker in [
            "build --locked --offline -p yinz-plugin-sdk --bin sdk_runner --features test-support,ui",
            "sdk runner validated",
            "build --locked --offline -p yinz-plugin-sdk --bin sdk_runner --features test-support,ui",
            "build --locked --offline -p rust-plugin-examples --bins",
            "integration sdk validated",
        ] {
            remaining = remaining
                .split_once(marker)
                .unwrap_or_else(|| panic!("missing {marker} in {calls}"))
                .1;
        }
        let (_, after_build) = calls
            .split_once("16|build --locked -p rust-clock --bin rust-clock\n")
            .unwrap_or_else(|| panic!("missing clock build in {calls}"));
        assert!(
            after_build.contains("-p yinz-integration-tests\nclock validated\n")
                || after_build
                    .contains("-p yinz-integration-tests -- --test-threads=1\nclock validated\n"),
            "{calls}"
        );
        for root in ["yinz-tile", "yinz-tile-markdown"] {
            let expected = format!(
                "3|tree --locked -p {root} --edges normal,build --target all --prefix none --format {{p}} --color never"
            );
            assert!(calls.lines().any(|line| line == expected), "{calls}");
        }
        assert!(
            calls.contains("3|tree -q -p yinz -e normal,build --prefix none"),
            "{calls}"
        );
        assert!(
            calls.contains("3|tree -q -p yinz-integration-tests -e normal,build,dev --prefix none"),
            "{calls}"
        );
        assert!(calls.contains("3|fmt --all --check"), "{calls}");
        assert!(
            calls.contains("3|clippy --workspace --all-targets --all-features -- -D warnings"),
            "{calls}"
        );
        assert!(calls.contains("3|nextest list --profile unit --workspace --exclude yinz-integration-tests --features yinz-plugin-protocol/process-supervisor,yinz-plugin-protocol/test-support --features yinz-builtins/web-render --features yinz-native-terminal/attachment-test-support --message-format json"), "{calls}");
        if failure == "0" {
            assert!(!calls.contains("plugins check --file"), "{calls}");
            assert!(!calls.contains("plugins format --file"), "{calls}");
        }
        if no_nextest == "0" {
            assert!(
                calls.contains(
                    "3|nextest run --profile unit --workspace --exclude yinz-integration-tests --features yinz-plugin-protocol/process-supervisor,yinz-plugin-protocol/test-support --features yinz-builtins/web-render --features yinz-native-terminal/attachment-test-support\nsdk runner validated\n"
                ),
                "{calls}"
            );
            assert!(
                calls.contains("3|test --doc --workspace --exclude yinz-integration-tests\nsdk runner validated\n"),
                "{calls}"
            );
            assert!(
                calls.contains("16|nextest run -p yinz-integration-tests\n"),
                "{calls}"
            );
        } else {
            assert!(
                stdout.contains(">> Failed: regression inventory"),
                "{stdout}"
            );
            assert!(
                calls.contains(
                    "3|test --no-fail-fast --workspace --exclude yinz-integration-tests --features yinz-plugin-protocol/process-supervisor,yinz-plugin-protocol/test-support --features yinz-builtins/web-render --features yinz-native-terminal/attachment-test-support --\nsdk runner validated\n"
                ),
                "{calls}"
            );
            assert!(
                calls.contains("16|test -p yinz-integration-tests -- --test-threads=1\n"),
                "{calls}"
            );
        }
        if failure == "1" {
            assert!(
                stdout.contains(
                    ">> Failed: integration-test features, format --check, lint, test, integration-test"
                ),
                "{stdout}"
            );
        }
        if graph_failure == "1" {
            assert!(
                stdout.contains(">> ci phase dependency boundaries: failed"),
                "{stdout}"
            );
            assert!(
                stderr.contains("Failed to resolve the yinz-tile-markdown plugin dependency graph")
                    && stderr.contains("fixture could not resolve Markdown dependencies"),
                "{stderr}"
            );
            assert!(
                stdout
                    .lines()
                    .any(|line| line == ">> Failed: dependency boundaries"),
                "{stdout}"
            );
            for phase in [
                "integration-test features",
                "protobuf contracts",
                "regression inventory",
                "format --check",
                "lint",
                "test",
                "integration-test",
            ] {
                assert!(
                    stdout.contains(&format!(">> ci phase {phase}: passed")),
                    "{stdout}"
                );
            }
        }
    }
}

#[test]
fn live_proto_targets_generate() {
    let root = tempfile::tempdir().unwrap();
    let targets = [
        (
            "yinz-ipc/src/client_server_contract",
            "yinz-ipc/assets/prost_ipc",
            "generated_client_server_api.rs",
            "client_fixture",
            "ClientMessage",
        ),
        (
            "yinz-ipc/src/nested_session_contract",
            "yinz-host-protocol/assets/prost_nested_session",
            "generated_nested_session_api.rs",
            "nested_fixture",
            "NestedMessage",
        ),
    ];
    for (src, _, _, package, message) in targets {
        let src = root.path().join(src);
        fs::create_dir_all(&src).unwrap();
        fs::write(
            src.join("fixture.proto"),
            format!(r#"syntax = "proto3"; package {package}; message {message} {{}}"#),
        )
        .unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("proto")
        .env("CARGO_MANIFEST_DIR", root.path().join("xtask"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    for (_, out, include, package, message) in targets {
        let out = root.path().join(out);
        let index = fs::read_to_string(out.join(include)).unwrap();
        assert!(index.contains(&format!("pub mod {package} {{")));
        assert!(index.contains(&format!(r#"include!("{package}.rs");"#)));
        let definitions = fs::read_to_string(out.join(format!("{package}.rs"))).unwrap();
        assert!(definitions.contains(&format!("pub struct {message} {{")));
    }
    assert!(!root.path().join("yinz-plugin-api").exists());
    let verify = || {
        Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(["proto", "--check"])
            .env("CARGO_MANIFEST_DIR", root.path().join("xtask"))
            .output()
            .unwrap()
    };
    assert!(verify().status.success());
    // Neither a recent include nor a recent generated file proves the bytes are current.
    for (_, out, include, package, _) in targets {
        for name in [include.to_string(), format!("{package}.rs")] {
            let stale = root.path().join(out).join(name);
            let contents = fs::read(&stale).unwrap();
            fs::write(&stale, "out of date").unwrap();
            let output = verify();
            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("cargo x proto"));
            assert_eq!(fs::read(&stale).unwrap(), b"out of date");
            fs::write(stale, contents).unwrap();
        }
    }
}
