# Plugin tests

For standalone plugins, use the [Rust SDK Harness](PLUGIN_SDK.md#test-without-a-session)
in `yinz plugins docs sdk`. In a disposable session, [launch the plugin](PLUGINS.md#manage-a-plugin),
exercise it, reload it and check its log. Repeat with a second client
if it shares state.

The checks below require the Yinz repository. Run relevant cases from its root.

## Installed builtin coverage

Register tests in [`builtin_cases!`](../yinz-integration-tests/tests/plugin_testing.rs)
and implement them in [builtin_sessions](../yinz-integration-tests/tests/unit/builtin_sessions/).
Each case installs shipped assets. The `_stale` variants keep obsolete scripts
across reinstall. Inventory tests compare registry and cases and reject
Scheme files in a clean install.

Replace `agent_exit` with the builtin's Rust name.

```sh
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^installed_builtin_agent_exit(_stale)?$/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(/^builtin_inventory_/)' --no-tests fail
```

New-agent and context-menu cover agent-service. `host_command_*` in
`headless_plugins` covers host-command. Web tests follow below.

For registry, packaging or client attachment changes, select from these checks.

```sh
cargo x test -p yinz-builtins -p yinz -E 'test(/registry_lookup_is_exact|builtin_sdk_runner_default_cli/)' --no-tests fail
cargo x test -p xtask -E 'test(/workspace_excludes_retired_engine|retired_engine_inventory/)' --no-tests fail
cargo x test -- -p yinz --features builtin-sdk-fixture --test portable_cli -E 'test(/^builtin_sdk_inspection_/) + test(/^shared_test_/)' --no-tests fail
```

### Builtin web app

Test publication, routing, static assets and terminal replay separately.
The default gate runs the frontend tests and the pane tests with vendored
xterm. Both need Node.js 20 or newer and no additional packages.

```sh
cargo x test -- -p yinz-builtins --features web-render --no-tests fail -E 'test(/web/)'
cargo x test -p yinz-plugin-host -E 'test(web_routes)' --no-tests fail
cargo x test -p yinz --bin yinz -E 'test(web_tests::)' --no-tests fail
node --test yinz-builtins/src/unit/web/*.test.mjs
cargo x test -p yinz-panes -E 'test(replays_cells_and_cursor_in_xterm)' --no-tests fail
```

The [HTTP tests](../yinz-integration-tests/tests/unit/web.rs) use the real
listener, authentication and plugin host. The production case runs a scripted
shell. Registered section tests cover reload, crash and unload without a browser.

```sh
cargo x integration-test -j 16 -E 'test(/web_builtin_production_http|web_registered_sections_|web_agents_annotations_http/)' --no-tests fail
```

The ignored Firefox tests cover the installed pages and native login.
One suite intercepts the agent API with fixtures. Another stages an
SDK plugin to register sections. Use Node 20 or later and install the
pinned Playwright package and Firefox in this worktree.

```sh
npm ci --prefix yinz-builtins/src/unit/web/browser --ignore-scripts --no-audit --no-fund
env PLAYWRIGHT_BROWSERS_PATH="$PWD/target/web-browser" \
  node yinz-builtins/src/unit/web/browser/node_modules/playwright/cli.js install firefox
env PLAYWRIGHT_BROWSERS_PATH="$PWD/target/web-browser" \
  cargo x integration-test --run-ignored only -E 'test(web_builtin_browser_phone_flows)' -j 16 --no-tests fail
```

Select [default suite scenarios](../yinz-builtins/src/unit/web/browser/run.mjs)
by setting these variables on the last command.

| Variable | Selection |
|---|---|
| `YINZ_WEB_BROWSER_FILTER` | Case-sensitive substring of the scenario name |
| `YINZ_WEB_BROWSER_SHARD=k/n` | Every nth scenario starting at k (one-based), after filtering |
| `YINZ_WEB_BROWSER_EXPECT=N` | Require exactly N selected scenarios |

Empty selections fail. The sections suite always runs in full. Screenshots
and geometry go to `target/web-browser-results/`. Check physical touch,
virtual keyboards, Safari, Tailscale and real agents separately.

Set `YINZ_WEB_BROWSER_SMOKE` to a Python driver for
`web_sdk_authenticated_routes_pages_assets_and_failures`. The driver receives
the listener address and must stop its browser before returning.

## External plugin coverage

[Build and stage the examples](PLUGINS.md#rust-manifest-examples). Test command
and reply matching, actor identity, denied calls and reloads with a real host.
`cargo x` retains the SDK runner for host tests and examples for integration
tests. Installed plugins need neither fixture variable.

```sh
cargo x test -p rust-plugin-examples
cargo x test -p yinz-plugin-host -E 'test(/ordinary_host_lifecycle|ordinary_named_worker_binding|interrupt_during_host_reply/)' --no-tests fail
cargo x integration-test -- --test plugin_testing -j 16 -E 'test(external_fixture_)' --no-tests fail
```

See [SDK conformance checks](../yinz-plugin-sdk/DEPENDENCIES.md#native-conformance)
for the v1 peer and [reference replay](../yinz-plugin-host/src/unit/plugin_tests/fixtures/reference/README.md)
for historical traces. The [JSON v1 delivery baseline](PLUGIN_DELIVERY_BASELINE.md)
measures real parent and worker callbacks in an opt-in host test.

### Codec release checks

1. Verify the [registry and transcript](PLUGIN_POSTCARD.md#compatibility-checks),
   JSON schema, mixed-release processes and independent binary peers.
   Use the local object for the last shipped release and its locked
   dependencies. Record both commits, negotiated versions and any
   limitations. Expect JSON with a JSON-only peer and for shared parents
   advertising `pipe` and their workers. Exclude JSON runs from binary
   measurements.
2. Run the checks below for the default, forced JSON, legacy Initialize,
   interrupted selection, the JSON-only walkthrough and the Rust examples.
   The existing fixtures need no new SDK or codec dependency.
3. Repeat the [delivery comparison](PLUGIN_DELIVERY_COMPARISON.md#reproduce)
   for a codec change. Review per-case regressions as well as total
   allocation, wire and CPU costs. Include the results, supported revisions
   and [rollback instructions](PLUGIN_POSTCARD.md#diagnostics-and-rollback)
   in release notes.
4. In a disposable session, exercise a trusted plugin with a named worker.
   Verify each generation's codec and reply before and after forcing JSON.
   Restore automatic selection, reload and confirm old replies cannot
   reach the replacement. Check the previous runner can still start.

```sh
cargo x test -- -p yinz-plugin-host --lib -E 'test(host_command_large_read) + test(postcard_named_command_provider_and_worker_selection)' --no-tests fail
cargo x test -- -p yinz-plugin-host -p yinz-plugin-protocol -p yinz-plugin-sdk -p yinz -E 'test(manifest_worker_sdk_round_trip) + test(postcard_fallback_and_fresh_selection) + test(manifest_cli_handshake) + test(postcard_ready_accepts_an_old_hosts_large_json_initialize) + test(sdk_v1_lifecycle_one_host_call) + test(postcard_incomplete_selection)' --no-tests fail
cargo x test -- -p yinz-plugin-protocol -p yinz-config -E 'test(documented_frames_match_goldens) + test(walkthrough_replays_framed_session) + test(plugin_runners_parse_roundtrip) + test(complete_manifest_inventory) + test(validates_the_documented) + test(validates_workspace_member_build_example)' --no-tests fail
cargo x test -- -p yinz -p yinz-plugin-sdk -E 'test(plugins_docs_) + test(the_documented_revision_is_the_one_whose_version_the_host_knows)' --no-tests fail
cargo x test -- -p rust-clock -p rust-plugin-examples --no-tests fail
```

### Manifest paths

On Linux and macOS, the fixture guard requires the native capabilities and
effective permissions used by the test. The ignored platform checks need
mount evidence and working `openat2` on Linux, plus Bubblewrap for the procfs
case, or APFS on macOS. The ignored Cargo fixture needs a writable private
temporary directory outside any workspace with no ancestor Cargo config.

```sh
env YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 cargo x test -p yinz-config --lib -E 'test(/^plugin_manifest::path_tests::/) + test(documented_public_reader_paths)' --no-tests fail
cargo x test -p yinz-config --lib --run-ignored only -E 'test(/^plugin_manifest::path_tests::strict_(linux|darwin)_(ordinary_links|links_without_proc|attachment|apfs_attachment)$/)' --no-tests fail --no-capture
cargo x test -p yinz-session --lib -E 'test(/discover_manifest_path_public_api|manifest_build_output_public_api|manifest_cargo_fixture_cleanup/)' --no-tests fail
cargo x test -p yinz-session --lib --run-ignored only -E 'test(manifest_cargo_build_output)' --no-tests fail
```

Two additional ignored Linux checks require a non-root user, working
procfs, comparable mount IDs and private fixtures on this worktree's
target filesystem. Their source checks the fixture directory name.

```sh
env YINZ_TEST_TMPDIR=target/issue-731-fixtures YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 \
  cargo x test -p yinz-config --lib --run-ignored only -j 1 --no-tests fail \
  -E 'test(/::(linux_opaque_directory_roster|strict_linux_opaque_public)$/)'
```

### Configured web recovery

The host checks listener ownership and alias pinning. Integration cases
exercise failed publication, recovery at the original URL, preservation of
bearer tokens and push subscriptions, and explicit restarts.

```sh
cargo x test -p yinz-plugin-host -E 'test(web_startup_)' --no-tests fail
cargo x integration-test -j 16 -E 'test(web_startup_)' --no-tests fail
```
