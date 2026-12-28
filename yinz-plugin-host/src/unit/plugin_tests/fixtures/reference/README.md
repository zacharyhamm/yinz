# Original runtime references

These compressed JSON traces capture the original Wasm and Deno plugins.
Keep their test keys and source fingerprints stable. Do not regenerate
expectations from the implementation under test. The current tests only
replay traces. Original runtimes are available in Git history.

Each filename identifies a scenario, plugin and instance. Each trace records
its engine, source SHA-256, configuration and ordered lifecycle steps. Wasm
fingerprints cover the artifact, Deno fingerprints cover the source tree
and SDK, and bar traces cover both implementations. Inspect a trace with
`gzip -dc path/to/fixture.json.gz | python3 -m json.tool`.

[Replay](../../reference_trace.rs) checks inputs, host commands and replies,
update decisions, rendered cells and styles, and filesystem and database
effects. Changed inputs and unused steps fail. Paths use `<fixture-root>`.
Unordered subscriptions, generated identifiers and bindings from unordered
maps are normalized. Explicit binding order matters.

Keep intentional differences local to the relevant parity test. Examples
include replacing WASI file access with host calls, clipping narrow rows,
and matching commands under the current SDK. Some recordings themselves
were adapted for theme, navigation and configuration changes or trimmed
when features were retired. Check trace metadata and the corresponding
[test source](../../) before changing an expectation.

From the repository root, select the affected replay tests. Set
`YINZ_REFERENCE_TRACE_DIR` to try a separate fixture directory.

```sh
cargo x test -p yinz-plugin-host -E 'test(parity) | test(plugin_tests::status_bar) | test(plugin_tests::tab_bar) | test(plugin_tests::compact_bar) | test(reference_trace::reference_trace_)' -j 16 --no-tests fail
```
