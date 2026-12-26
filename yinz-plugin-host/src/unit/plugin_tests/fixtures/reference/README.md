# Original runtime references

These compressed JSON files contain observations from the original Wasm and Deno plugins.
The migration compared each original plugin with its Scheme port before removing the old runtimes.
The fixtures preserve that evidence and continue to test the current Scheme and Rust implementations.

The validation ran on 2026-10-14 with this worktree's own Wasm artifacts and native compilation worker.
It used `rustc 1.99.0 (b940084d7 2026-09-28)` on `x86_64-unknown-linux-gnu`.
The worktree started at commit `c3a073b34144ee786b6f7cbcca5dc698439cd811`.
Its migration changes were uncommitted during capture.

The migration recorded these completed validation runs:

| Run | Result | Migration log filename |
|---|---|---|
| Live original-runtime comparisons with engine and builtin checks | 285 passed | `yinz-steel-full-actual-parity.log` |
| Complete live status, tab, and compact bar comparisons | 27 passed | `yinz-steel-bar-trace-live.log` |
| Original-runtime capture | 121 passed, producing 204 fixtures | `yinz-steel-reference-full-capture.log` |
| Reference replay with migrated host and installed-test checks | 247 passed, including all 121 comparisons and 3 trace integrity checks | `yinz-steel-reference-host-migration-verified.log` |

The runs overlap and their test counts are not additive.
The log filenames identify the migration's temporary validation logs, which are not part of this directory.
The 204 captured fixtures contained 155,611,723 bytes of JSON, stored in 3,384,061 compressed bytes.

The configuration-palette fixture's navigation and combined scalar form were adapted directly
from main's TypeScript implementation and SDK at `539b78afe`. Its `adaptation` metadata records
this intentional change; the original source fingerprint, host snapshots, configuration write,
and completion remain intact. These changed display expectations were not captured from Steel.

The Agents fixtures adapt the original render streams for the pane readability change.
Their `adaptation` metadata identifies this change. Text style levels changed, and
opaque text plus empty rows now apply the semantic theme background across the viewport.
The original text, coordinates, selection markers, lifecycle inputs, host calls, replies, and source fingerprints remain intact.
Independent style transformations produced these expectations. The current renderer was checked against them.

The Agents archive-history fixture also adapts two focus commands for activity-first ordering.
Waiting pane 8 now precedes focused pane 7, so Up then Down returns to pane 7.
Its `activity_ordering` adaptation metadata records the two commands changed from pane 8 to pane 7.
This expectation follows the navigation sequence; it was not captured from Steel.
Original source fingerprints, inputs, render streams, update decisions, replies, and unrelated calls remain intact.

The notes and todos feature removal drops its dedicated fixtures and lifecycle steps.
Surviving fixtures omit retired entity declarations, todo import calls, and empty
root-move mutations. The legacy project import fixture adjusts marker IDs for the
removed todo imports. Original source fingerprints and unrelated observations remain
intact; these edits were derived from the recorded calls, not captured from Steel.

Plugins now run headless unless they declare a pane. The headless-plugin change drops
`HideSelf`, file-finder's `PaneUpdate` subscription, and new-agent's duplicate-mode
`SetSelectable` and `RenamePluginPane` in replay. This touches all 20 file-finder fixtures and
5 new-agent fixtures. None of these calls had a reply. Recorded calls and source fingerprints
are unchanged; the fixture files are not edited.

The shipped config's Agent-mode `d` now duplicates with `LaunchPlugin "duplicate-agent"`
rather than `LaunchOrFocusPlugin`, so that every press starts its own headless instance.
Replay compares keymap inputs, and configuration presets the configuration plugin writes,
in the recorded `LaunchOrFocusPlugin` spelling. The fixture files are not edited.

Each fixture records its original source SHA-256, engine, plugin, configuration, and ordered lifecycle steps.
The Wasm fingerprint covers the original artifact bytes.
The Deno fingerprint covers the embedded source tree and SDK.
Bar fingerprints cover both original implementations.
Each filename identifies a test scenario, plugin, and instance number within that scenario.
Keybinding fixtures from configuration maps are sorted before either guest receives them because the maps have no stable iteration order.
Tests with explicitly ordered custom bindings keep that order.

Steps retain inputs, update decisions, typed host commands, and render streams.
Wasm traces also retain decoded host replies, including failures.
Deno and bar traces retain their deterministic host settings and command results.
Bar traces retain status-tip cache changes and controlled random choices.
The Session Manager, Layout Manager, and Plugin Manager traces were removed with
those windows. Their replacements have palette unit and real-session integration tests.

Replay runs the Scheme plugin and the test's host services normally.
The shared-test, link, multiple-select and tab-bar traces now test their Rust SDK implementations instead.
The original link plugin read files through WASI, so its traces have no filesystem calls.
Its replay adds the expected `FsList` and `FsMetadata` calls; the fixture files are not edited.
The file-finder traces also test its Rust SDK implementation.
Their replay adds the `FsRemove`, `FsMetadata` and `FsRead` calls that replaced WASI file access.
Their structured listing script has one adaptation: it keeps partial results when `find` fails.
The fixture files are not edited.
It also executes recorded Wasm commands against the independent reference backend and checks each reply.
The tests compare commands, update decisions, rendered terminal cells and styles, and database and filesystem effects.
Replay fails if the input sequence changes or a fixture has unused steps.
Only temporary fixture-root paths are replaced with `<fixture-root>`.
Existing normalization rules still apply, including unordered subscriptions and asynchronous request identifiers.

The multiple-select recordings replay against the Rust plugin that replaced its Scheme port.
They compare commands, update decisions and cells in the same way. The original wrapped text that
did not fit, and the Rust plugin clips it. Nine renders at 34x12 and 20x6 (columns by rows) therefore
compare the affected rows with explicit clipped text. The fixture files are not edited.

The agent-exit recordings also replay against the Rust plugin that replaced its Scheme port.
Replay maps the recorded `__yinz_async` context key to `agent-exit` and drops the repeated
`Subscribe` calls, because the plugin subscribes once when it loads. It completes the recorded
`ProjectConfigRead` reply with the `root` and `source` fields that the typed SDK requires.
Two of the 91 recorded steps differ on purpose: Esc after Enter in
`agent_exit_deno_steel_runtime_parity` instances 0 and 1. The original closed a second time, which
could close the pane that Enter had just restarted. The Rust plugin ignores keys once it has closed.
The test asserts both recorded steps and their count. The fixture files are not edited.

The new-agent recordings also replay against the Rust plugin that replaced its Scheme port, and
compare commands, update decisions and cells. These are the only intended differences:

- The SDK supplies the plugin's identity, so `GetPluginIds` is not sent.
- The SDK owns the `RunCommandResult` subscription and the correlation of both Git probes.
- A finished probe is answered once. The project-probe recording delivers two second replies,
  at steps 22 and 42, and the original applied each. The plugin ignores both, and the replay
  fails unless it counts exactly two. Unit tests cover a first reply without an exit code.
- A duplicate that has closed itself gets no more input, so the recorded `Esc` is not delivered.
- The host identifies the overlay panel by its pane tabs instead of the Agents plugin's URL.
- Claude's inline hook settings include the question responder added after the recording.

The fixture files are not edited.

The project-store recordings also replay against the Rust plugin that replaced its Scheme port.
Replies, published context and stored rows must match exactly. The test names every expected
difference in a constant and checks how often each one occurs in each scenario. They are the
columns of registry, run and provider reads; version 8 of `agent_run_entry`; the project sources
in `SetProjectContext`; the agent service lookup and the sender and sequence of its snapshots; the
guards on the import and on discovery; the listing of `/cache` that replaced WASI file access; one
identity read instead of two; the run check before a search of one run and the skipped entry reads
of an absent run; the provider agent of live panes; and the ignored requests from plugins. Any
other difference, or another count, fails. The fixture files are not edited.

The strider recordings also replay against the Rust plugin that replaced its Scheme port. They
compare commands, update decisions and cells, with six differences:

- The plugin rejects clicks on the header, as the Scheme port did. The original opened the first
  entry instead.
- Three recorded listings arrive without the `HostFolderChanged` event that a real host sends
  first: after Left, Ctrl+E and `/`. The plugin ignores listings until the host confirms the
  folder, so the replay delivers that event and expects its `ScanHostFolder`.
- The navigation recording leaves the scan of `/work/docs` unanswered. Before opening
  `/work/alpha.rs`, the plugin checks `/host/alpha.rs` with `FsMetadata` in the current folder.
- The `new.txt` listing in the hidden-files recording answers no scan. Listings do not name their
  folder, so an extra one can come from an earlier folder. The plugin reads the folder again, and
  the replay expects one more `ScanHostFolder`. Both renders while waiting show `Refreshing /work`
  in place of the path and Enter hint because selection is disabled.
- The original matched the pointer against a window two rows taller than the visible list. The
  plugin selects the row under the pointer, so the two renders after the recorded hover and click
  compare their three list rows with explicit expected rows.
- The original did not redraw when Ctrl+C cleared a search. The pointer can only select rows that
  are on screen, so the plugin redraws to show the full list again. The replay expects that redraw.

The configuration recordings also replay against the Rust plugin that replaced its Scheme port.
They compare the load and preset commands, update decisions and cells. The recorded keymap
predates the notification shortcuts, so it matches no preset and the replay first confirms the
leaders that the pane found. The recordings have no session name, so the pane reads and stores no
ownership. These are the only intended differences:

- The pane sends `RebindKeysGuarded` instead of `RebindKeys`. It moves the shortcuts that are live,
  where the original bound every generated shortcut again. The test compares each shared binding
  and accounts for every other one.
- The pane refuses a leader that the keyboard cannot send, so the replay says that it can send
  exact chords.
- With Alt Esc as the toggle of a keymap that has none in Select mode, the pane changes nothing.
- During unlock capture, the footer explains how to replace the key or cancel with Esc.
- It shows an applied leader at once and no leader for an empty keymap. The original showed the
  former leader in both cases.
- A line that does not fit is clipped, has a shorter form, or wraps within the pane. The original
  wrapped it at the edge and scrolled. The test lists every row that differs, by size.
- The first run has three steps instead of one. Its unit tests cover them, and the recording of
  the single step is kept without a replay.

The fixture files are not edited.

The configuration-palette test takes the steps of its recording in the Rust plugin: find a setting,
open it, change it. The pages have been designed again since, so their texts and layout are not
compared. The test compares the IDs of the rows, the value that the form opens with, when the plugin
reads the configuration, and the one write. The recording ends by closing the palette. The Rust
plugin goes back to the list instead, and the test requires both. The fixture file is not edited.

The tab-bar recordings compare every cell with the Rust plugin, along with commands and update
decisions, except in frames that the Rust plugin has to draw differently:

- The recorded row overran the pane and wrapped. The Rust plugin fits every row.
- What fits changed at that width. These are rows that filled the last column, which the Rust plugin
  keeps free, and four rows at 168 columns where a joined family emoji, which fills more columns than
  its text width, leaves no room for the next tab.
- The recorded row hid tabs without an overflow marker, and the Rust row has a marker or every tab.
  The original dropped all its markers when they did not all fit.

As a pane narrows, the Rust plugin gives up the plus button, the status, one of two markers, the
session name, most of the active tab's name, the host name and the last marker, and then cuts the
row. Each test asserts exact counts for the three cases and requires every exempt Rust row to fit.
Hovers and clicks on an exempt frame are not replayed, because its targets have moved. Unit tests and
`tab_bar_rows_never_wrap_and_keep_the_active_tab_and_markers_at_any_width` cover those widths.

The tab-bar recordings predate tab groups, so they cover a single row, and they used a 40-column
name cap where the shipped one is 45. Replay sets that cap. The group row and the shipped cap have
unit tests in `yinz-builtins/src/unit/tab_bar.rs`. The fixture files are not edited.

## Run the comparisons

The tests always replay the checked reference fixtures.
Run this command from the repository root:

```sh
cargo x test -p yinz-plugin-host -E 'test(parity) | test(plugin_tests::status_bar) | test(plugin_tests::tab_bar) | test(plugin_tests::compact_bar) | test(reference_trace::reference_trace_)' -j 16
```

Set `YINZ_REFERENCE_TRACE_DIR` to read a separate fixture directory for experiments.
The original runtime sources remain available in repository history.
There is no capture mode in the current tests.
Do not replace reference fixtures with observations from the Scheme implementation.

Inspect a fixture with `gzip -dc path/to/fixture.json.gz | python3 -m json.tool`.
Compression changes storage only. It preserves the full JSON trace and its provenance.


The retirement of Arrange by project removes its requests and effects from the
project-store and agent-service captures. Ordinary timers and host replies keep
their recorded inputs and effects. Replay ignores the former default Tab-mode
`a` binding in captured keymap inputs. The source fingerprints remain those of
the original captures.

Compact bar recordings drive the bundled Rust SDK harness. The current layout
fits tabs and markers within the viewport, so click destinations follow the
visible regions. The original recordings predate the current Agents shortcuts.
