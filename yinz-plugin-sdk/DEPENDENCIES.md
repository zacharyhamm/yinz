# Building and testing Rust plugins

See the [crate documentation](src/lib.rs) for a complete plugin and a
Git revision recipe. The [standalone consumer](src/unit/consumer) uses a
local path with a separate lockfile. The [harness](src/testing.rs) drives
the same dispatcher and callback queue without starting a session.

The [Rust chapter](../docs/PLUGIN_SDK.md#rust-sdk) pins local revision
`7aa908c1fa5fc98b49c4f8ace2b27bfba0640511`, which reports SDK
version `0.1.3`. From the consumer directory
`../../..` selects that checkout's SDK. The path builds below verify
local sources only. Git availability and its lockfile require a separate
published revision check.

## Offline checks

Run from the workspace root with stable Rust, rustdoc, cargo-nextest,
protoc and the configured linker. Cache the registry index and locked
sources for both workspaces first. The test driver also builds xtask and
the native Yinz worker. Dependency boundary tests query all targets.

```sh
cargo build --locked --offline -p yinz-plugin-sdk --lib
cargo build --locked --offline --manifest-path yinz-plugin-sdk/src/unit/consumer/Cargo.toml --bins --example palette --example command_call
cargo build --locked --offline --manifest-path yinz-plugin-sdk/src/unit/consumer/Cargo.toml --no-default-features --features ui --example ui
cargo build --locked --offline --manifest-path yinz-plugin-sdk/src/unit/consumer/Cargo.toml --no-default-features --features markdown --example markdown
env CARGO_NET_OFFLINE=true cargo x test -p yinz-plugin-sdk
env CARGO_NET_OFFLINE=true cargo x test -- -p yinz-plugin-sdk --no-default-features --features ui --no-tests fail -E 'test(sdk_ui_)'
env CARGO_NET_OFFLINE=true cargo x test -- -p yinz-plugin-sdk --no-default-features --features markdown --no-tests fail -E 'test(sdk_markdown_)'
env RUSTDOCFLAGS=-Drustdoc::broken_intra_doc_links cargo doc --locked --offline -p yinz-plugin-sdk --lib --no-deps
cargo test --locked --offline --doc -p yinz-plugin-sdk --no-default-features --features ui
cargo test --locked --offline --doc -p yinz-plugin-sdk --features ui,test-support
cargo test --locked --offline --doc -p yinz-plugin-sdk --no-default-features --features markdown
```

A package-only selection runs doctests. Name filters skip them.
`test-support` enables the harness. `ui` adds `yinz-tile` and `markdown`
also enables `ui` and adds `yinz-tile-markdown`. Check the resolved tree
for this revision and target with Cargo.

```sh
cargo tree --locked --offline -p yinz-plugin-sdk -e normal
cargo tree --locked --offline -p yinz-plugin-sdk -e normal --features ui
cargo tree --locked --offline -p yinz-plugin-sdk -e normal --features markdown
cargo x test -p xtask -E 'test(current_workspace_respects_dependency_boundaries)' --no-tests fail
```

## Manifest worker round trip

Linux and macOS host tests retain this checkout's `sdk_runner` as
`YINZ_TEST_SDK_RUNNER` alongside the production worker and independent v1 peer.

```sh
cargo x test -p yinz-plugin-host -E 'test(manifest_worker_sdk_round_trip)' --no-tests fail
```

## Native conformance

Protocol-only tests need an explicit opt-in to build the SDK runner.
On Linux and macOS, run the ignored SDK cases and scripted v1 control separately.

```sh
env YINZ_TEST_BUILD_SDK_RUNNER=1 cargo x test -- -p yinz-plugin-protocol \
    --features process-supervisor,test-support --test v1_conformance \
    -j 1 --no-tests fail --run-ignored only --retries 0 -E 'test(/^sdk::/)'
cargo x test -- -p yinz-plugin-protocol --features process-supervisor,test-support \
    --test v1_conformance -j 1 --no-tests fail
```
