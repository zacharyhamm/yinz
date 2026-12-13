# Building and testing Rust plugins

See the [crate documentation](src/lib.rs) for a complete plugin and a
Git revision recipe. The [standalone consumer](src/unit/consumer) uses a
local path with a separate lockfile. The [harness](src/testing.rs) drives
the same dispatcher and callback queue without starting a session.

## Offline checks

Run from the workspace root with stable Rust, rustdoc, cargo-nextest,
protoc and the configured linker. Cache the registry index and locked
sources for both workspaces first. The test driver also builds xtask and
the native Yinz worker. Dependency boundary tests query all targets.

```sh
cargo build --locked --offline -p yinz-plugin-sdk --lib
cargo build --locked --offline --manifest-path yinz-plugin-sdk/src/unit/consumer/Cargo.toml
env CARGO_NET_OFFLINE=true cargo x test -p yinz-plugin-sdk
```

The package-only test command runs the unit tests and then
`cargo test --doc -p yinz-plugin-sdk`. Look for the compiled `src/lib.rs`
main and the executed `src/testing.rs` harness example. A name filter
skips the doc phase.

## Native conformance

Run on both Linux and macOS. The opt-in retains this checkout’s compiled
SDK runner for the protocol tests. Each exact selection must report one
matching PASS. Run the scripted v1 control separately.

```sh
set -e
for name in sdk_deferred_delivery sdk_deferred_cleanup \
    sdk_v1_lifecycle_one_host_call sdk_attachment_cleanup \
    sdk_stdout_stray_output sdk_panic_after_reply sdk_inherited_stdio_cleanup \
    sdk_setup_and_bad_input sdk_deadline_kills_waiting_hook sdk_interrupt_reaps_runner
do
    env YINZ_TEST_BUILD_SDK_RUNNER=1 cargo x test -- -p yinz-plugin-protocol \
        --features process-supervisor,test-support --test v1_conformance \
        -j 1 --no-tests fail --run-ignored only --retries 0 --status-level pass \
        -E "test(=sdk::${name})"
done
cargo x test -- -p yinz-plugin-protocol --features process-supervisor,test-support \
    --test v1_conformance -j 1 --no-tests fail
```

The deferred delivery selection checks typed replies, attachment scope,
private permission outcomes and frame publication. The cleanup selection
checks timer delivery, one-shot diagnostics and unload with an open picker.
Both use an inert public v1 peer with scripted grants.

## Normal dependencies

Measured with Cargo and rustc 1.100.0 on `x86_64-unknown-linux-gnu` with
default features. The locked graph has 51 distinct name/version pairs
including the root. Paths below use `<workspace>` for the checkout.
The two direct dependencies enable no features. The protocol supervisor
and both fixture binaries are outside this graph. Rechecked for #411 with
the same toolchain and target. The normalized output matches #410 exactly.

```text
$ env CARGO_NET_OFFLINE=true cargo tree --locked -p yinz-plugin-sdk -e normal
yinz-plugin-sdk v0.1.2-alpha.40 (<workspace>/yinz-plugin-sdk)
├── yinz-plugin-protocol v0.1.2-alpha.40 (<workspace>/yinz-plugin-protocol)
│   ├── anyhow v1.0.104
│   ├── base64 v0.22.1
│   ├── serde v1.0.228
│   │   ├── serde_core v1.0.228
│   │   └── serde_derive v1.0.228 (proc-macro)
│   │       ├── proc-macro2 v1.0.107
│   │       │   └── unicode-ident v1.0.24
│   │       ├── quote v1.0.47
│   │       │   └── proc-macro2 v1.0.107 (*)
│   │       └── syn v2.0.119
│   │           ├── proc-macro2 v1.0.107 (*)
│   │           ├── quote v1.0.47 (*)
│   │           └── unicode-ident v1.0.24
│   ├── serde_json v1.0.140
│   │   ├── indexmap v2.14.0
│   │   │   ├── equivalent v1.0.1
│   │   │   └── hashbrown v0.17.1
│   │   ├── itoa v1.0.14
│   │   ├── memchr v2.7.6
│   │   ├── ryu v1.0.10
│   │   └── serde v1.0.228 (*)
│   └── yinz-types v0.1.2-alpha.40 (<workspace>/yinz-types)
│       ├── serde v1.0.228 (*)
│       ├── serde_json v1.0.140 (*)
│       ├── sha2 v0.11.0
│       │   ├── cfg-if v1.0.5
│       │   ├── cpufeatures v0.3.0
│       │   └── digest v0.11.3
│       │       ├── block-buffer v0.12.1
│       │       │   └── hybrid-array v0.4.13
│       │       │       └── typenum v1.20.1
│       │       ├── const-oid v0.10.2
│       │       └── crypto-common v0.2.2
│       │           └── hybrid-array v0.4.13 (*)
│       ├── strip-ansi-escapes v0.2.1
│       │   └── vte v0.14.1
│       │       └── memchr v2.7.6
│       ├── strum v0.28.0
│       ├── strum_macros v0.28.0 (proc-macro)
│       │   ├── heck v0.5.0
│       │   ├── proc-macro2 v1.0.107 (*)
│       │   ├── quote v1.0.47 (*)
│       │   └── syn v2.0.119 (*)
│       ├── unicode-segmentation v1.13.3
│       ├── unicode-width v0.2.2
│       ├── uuid v1.16.0
│       │   ├── getrandom v0.3.1
│       │   │   ├── cfg-if v1.0.5
│       │   │   └── libc v0.2.189
│       │   └── serde v1.0.228 (*)
│       ├── yinz-agent-types v0.1.2-alpha.40 (<workspace>/yinz-agent-types)
│       │   ├── serde v1.0.228 (*)
│       │   ├── serde_json v1.0.140 (*)
│       │   ├── sha2 v0.11.0 (*)
│       │   ├── strip-ansi-escapes v0.2.1 (*)
│       │   ├── strum v0.28.0
│       │   ├── strum_macros v0.28.0 (proc-macro) (*)
│       │   ├── thiserror v2.0.19
│       │   │   └── thiserror-impl v2.0.19 (proc-macro)
│       │   │       ├── proc-macro2 v1.0.107 (*)
│       │   │       ├── quote v1.0.47 (*)
│       │   │       └── syn v3.0.3
│       │   │           ├── proc-macro2 v1.0.107 (*)
│       │   │           ├── quote v1.0.47 (*)
│       │   │           └── unicode-ident v1.0.24
│       │   └── yinz-core v0.1.2-alpha.40 (<workspace>/yinz-core)
│       │       ├── colorsys v0.6.5
│       │       ├── regex v1.8.1
│       │       │   ├── aho-corasick v1.0.1
│       │       │   │   └── memchr v2.7.6
│       │       │   ├── memchr v2.7.6
│       │       │   └── regex-syntax v0.7.1
│       │       ├── serde v1.0.228 (*)
│       │       ├── serde_json v1.0.140 (*)
│       │       ├── strum_macros v0.28.0 (proc-macro) (*)
│       │       ├── thiserror v2.0.19 (*)
│       │       └── unicode-width v0.2.2
│       ├── yinz-core v0.1.2-alpha.40 (<workspace>/yinz-core) (*)
│       ├── yinz-layout-types v0.1.2-alpha.40 (<workspace>/yinz-layout-types)
│       │   ├── form_urlencoded v1.2.1
│       │   │   └── percent-encoding v2.3.1
│       │   ├── percent-encoding v2.3.1
│       │   ├── serde v1.0.228 (*)
│       │   ├── thiserror v2.0.19 (*)
│       │   ├── yinz-agent-types v0.1.2-alpha.40 (<workspace>/yinz-agent-types) (*)
│       │   └── yinz-core v0.1.2-alpha.40 (<workspace>/yinz-core) (*)
│       └── yinz-plugin-types v0.1.2-alpha.40 (<workspace>/yinz-plugin-types)
│           ├── base64 v0.22.1
│           ├── serde v1.0.228 (*)
│           ├── serde_json v1.0.140 (*)
│           ├── strum v0.28.0
│           ├── strum_macros v0.28.0 (proc-macro) (*)
│           ├── thiserror v2.0.19 (*)
│           ├── unicode-width v0.2.2
│           ├── yinz-agent-types v0.1.2-alpha.40 (<workspace>/yinz-agent-types) (*)
│           ├── yinz-core v0.1.2-alpha.40 (<workspace>/yinz-core) (*)
│           └── yinz-layout-types v0.1.2-alpha.40 (<workspace>/yinz-layout-types) (*)
└── yinz-types v0.1.2-alpha.40 (<workspace>/yinz-types) (*)
```
