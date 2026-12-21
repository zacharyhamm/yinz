use std::{fs, os::unix::fs::PermissionsExt, process::Command};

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
    fs::write(
        &binary,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$GATE_LOG\"\n",
    )
    .unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
    for (out, src, generated) in [
        (
            "yinz-ipc/assets/prost_ipc",
            "yinz-ipc/src/client_server_contract",
            "generated_client_server_api.rs",
        ),
        (
            "yinz-host-protocol/assets/prost_nested_session",
            "yinz-ipc/src/nested_session_contract",
            "generated_nested_session_api.rs",
        ),
    ] {
        let assets = root.path().join(out);
        fs::create_dir_all(&assets).unwrap();
        fs::write(assets.join(generated), "").unwrap();
        fs::create_dir_all(root.path().join(src)).unwrap();
    }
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
    yinz_test_support::write_warm_script(
        &cargo,
        r#"
printf '%s|%s\n' "$NEXTEST_TEST_THREADS" "$*" >> "$GATE_LOG"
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
  'build --locked --offline -p yinz-steel --example worker --example steel_history --features test-support')
    mkdir -p target/debug/examples && cp /usr/bin/true target/debug/examples/worker &&
      cp /usr/bin/true target/debug/examples/steel_history || exit 1 ;;
  'nextest run --profile unit'*|'test --no-fail-fast'*|'test --doc'*)
    [ "$YINZ_TEST_V1_RUNNER" = "$YINZ_TEST_CACHE_ROOT/worker/v1_runner" ] &&
      [ -x "$YINZ_TEST_V1_RUNNER" ] || exit 96
    [ "$YINZ_TEST_SDK_RUNNER" = "$YINZ_TEST_CACHE_ROOT/worker/sdk_runner" ] &&
      [ -f "$YINZ_TEST_SDK_RUNNER" ] && [ -x "$YINZ_TEST_SDK_RUNNER" ] || exit 94
    echo 'sdk runner validated' >> "$GATE_LOG"
    [ "$YINZ_STEEL_HISTORY" = "$YINZ_TEST_CACHE_ROOT/worker/steel_history" ] &&
      [ -x "$YINZ_STEEL_HISTORY" ] && [ -s "$YINZ_STEEL_HISTORY.receipt" ] || exit 97
    [ "$YINZ_STEEL_REFERENCE" = "$YINZ_TEST_CACHE_ROOT/worker/steel_reference" ] &&
      [ "$YINZ_STEEL_GENERATION" = "$YINZ_STEEL_REFERENCE" ] &&
      [ -x "$YINZ_STEEL_REFERENCE" ] && [ -s "$YINZ_STEEL_REFERENCE.receipt" ] || exit 91
    case "$*" in
      'nextest run --profile unit'*) [ "$YINZ_STEEL_UNIT" = unqualified ] && [ -z "$YINZ_STEEL_CONFIG" ] || exit 98 ;;
      'test --no-fail-fast'*) [ "$YINZ_STEEL_UNIT" = fallback ] && [ -z "$YINZ_STEEL_CONFIG" ] || exit 98 ;;
    esac
    [ "$YINZ_SOCKET_DIR" = "$YINZ_TEST_CACHE_ROOT/sockets" ] || exit 99
    exit "$GATE_FAILURE" ;;
  'build --locked --offline -p rust-plugin-examples --bins')
    for name in marker-project palette-table notification-policy agent-waiting forms custom-web; do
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
    for name in marker-project palette-table notification-policy agent-waiting forms custom-web; do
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
    for (failure, no_nextest, graph_failure) in [
        ("0", "0", "0"),
        ("1", "0", "0"),
        ("0", "1", "0"),
        ("0", "0", "1"),
    ] {
        let log = root.path().join("calls");
        fs::write(&log, "").unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_xtask"))
            .args(["ci", "check"])
            .env("CARGO", &cargo)
            .env("CARGO_MANIFEST_DIR", root.path().join("xtask"))
            .env("NEXTEST_TEST_THREADS", "3")
            .env("GATE_LOG", &log)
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
            failure == "0" && graph_failure == "0",
            "{stdout}\n{stderr}"
        );
        let calls = fs::read_to_string(log).unwrap();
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
        assert!(calls.contains("3|clippy --workspace"), "{calls}");
        if failure == "0" {
            assert!(!calls.contains("plugins check --file"), "{calls}");
            assert!(!calls.contains("plugins format --file"), "{calls}");
        }
        if no_nextest == "0" {
            assert!(
                calls.contains(
                    "3|nextest run --profile unit --workspace --exclude yinz-integration-tests\nsdk runner validated\n"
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
                calls.contains(
                    "3|test --no-fail-fast --workspace --exclude yinz-integration-tests --\nsdk runner validated\n"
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
}
