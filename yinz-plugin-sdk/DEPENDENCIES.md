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

On Linux or macOS, run the real host with this worktree’s SDK executable.
Host, protocol and workspace selections automatically build and retain `sdk_runner`
as `YINZ_TEST_SDK_RUNNER` alongside the production worker and independent
v1 peer where required.

```sh
cargo x test -p yinz-plugin-host -E 'test(manifest_worker_sdk_round_trip)' --no-tests fail
```

## Native conformance

The merge gate runs the scripted v1 peer and SDK conformance tests on Linux
and macOS. A protocol selection enables the supervisor and test support even
when the host is outside the selected packages. For a focused run use

```sh
cargo x test -p yinz-plugin-protocol --test v1_conformance --no-tests fail
```
