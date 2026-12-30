# JSON v1 plugin delivery baseline

[All 40 cases](plugin-delivery-json-v1.csv) cover 4,992 verified callbacks for
the Postcard comparison in #1470. With one parent, the average framed
`ModeUpdate` fell from 4,888 bytes with 26 bindings to 3,420 bytes with
separate bindings. A 16 KiB `PaneOutput` used 22,031 bytes per call.

See the [matched comparison](PLUGIN_DELIVERY_COMPARISON.md) for current
results, including regressions and the automatic selection decision.

## Repeat the measurement

The JSON implementation is from `926513e72f1e454733525aed3f0fab93eb958fc9`.
The CSV records one clean run at `44381029f8c827f1def843efdb84761b84187791`
with the [host test](../yinz-plugin-host/src/unit/delivery_baseline.rs) and
[SDK recorder](../yinz-plugin-sdk/src/unit/delivery.rs). It ran on Linux
7.4.0-aurora26, aarch64, Apple M5 Pro, rustc 1.101.0 and cargo-nextest 0.9.154.
Both the host test and the runner used unoptimized builds with debug info.

Run from the repository root on Linux or macOS with the
[build tools](../README.md#from-source) and cargo-nextest. Use nextest's
process isolation because allocation counters cover the whole process.
`cargo x` builds and stages this checkout's real SDK runner.

```sh
env YINZ_PLUGIN_FORCE_JSON=1 cargo x test -p yinz-plugin-host --lib --run-ignored only -E 'test(plugin_delivery_baseline)' --no-tests fail --no-capture
```

Check for a passing test before extracting the lines beginning with
`delivery,`. Remove that prefix to reproduce the CSV format. For a comparison,
use the same build profiles, machine and fixture order. Run several times
under similar load and match rows by fixture, route and recipient count.
Keep the probes around the corresponding codec operations if the wire path
moves. Timing varies with scheduling and instrumentation overhead.

## Workload and checks

One registered client (1) owns one or two headless manifest plugins. Each
loads a subscribed parent and its named worker `probe` in separate processes.
Both have fixed grants for `ReadApplicationState`, `ReadPaneContents`,
`PluginData` and `RunCommands`. The harness injects events directly at the
[bridge](../yinz-plugin-host/src/plugin_bridge.rs), bypassing the cost of
producing pane output, spawning commands or querying storage.

- Parent cases broadcast one `update_plugins` call per input to the attached
  client's subscribers. Each pinned executor calls `update_with_admission`
  and sends an Update through `plugin_process` to SDK `Plugin::update`.
- Worker cases make one `plugin_event` call per input per child generation.
  The executor routes to the worker inbox, where `worker_event` sends an
  Event through the same process transport to SDK `Worker::event`.

| Fixture | Identical inputs per recipient |
|---|---|
| `input` | 256 × `InputReceived` |
| `mode26`, `mode0` | 64 × locked mode, normal base. Parent input has a sentinel binding. The bridge replaces it with a–z bound to `NoOp`, or strips it for an `InitialKeybinds` subscriber. Workers receive the corresponding payloads directly. |
| `panes32` | 64 × one tab with 32 titled terminal panes |
| `sessions12` | 64 × 12 non-current sessions, each with two clients and four panes |
| `rows32` | 64 × `PluginDataChanged` with 32 integer, text and 256-byte blob rows |
| `pane64`, `pane16k` | 64 × `PaneOutput` for pane 7 with 64 or 16,384 bytes |
| `command64`, `command16k` | 64 × `RunCommandOutput` on stderr with the same byte sizes |

Byte offset *i* contains `(197 * i + 255) mod 256`, including every byte
value in each full cycle. Each burst of eight inputs drains the executor
before the worker inbox, then drains the test screen receiver. No callbacks
schedule further work. Begin and end messages bracket each case on both
routes. The SDK compares each event with the first after timestamping entry.
After the drain, the host checks the reported typed event against its fixture,
the role, generation, count and silence on the other route. The SDK checks
the actor. The host also checks frame and queue counts.

## Reading the CSV

Counts, bytes and times are totals across recipients for the case, except
for peaks, throughput and percentiles. Divide totals by `callbacks` to
compare per-delivery costs. All times are in nanoseconds.

| Columns | Measurement |
|---|---|
| `wire_B` | Bytes in outgoing Call frames including the four-byte length and envelope. Excludes replies, setup and control messages. Exchange ID digit counts can vary. |
| `host_allocs`, `host_B`, `host_peak_B` | Whole case from before the first input clone through the last drain, including test bookkeeping, replies and barriers. |
| `sdk_allocs`, `sdk_B`, `sdk_peak_B` | From receipt of the first frame byte through callback entry. The peak is the largest individual dispatch across recipients. |
| `encode_ns`, `decode_ns` | Calling thread CPU. Host event conversion including action filtering plus Call encoding. SDK frame decoding less native read CPU, plus typed event decoding. |
| `send_ns`, `read_ns` | Wall time inside host frame send including transport checks and backpressure, and SDK pipe reads after the first byte. The first read also waits for the next submission, so it is excluded. |
| `queue_ns` | Wall time from executor post to job entry, plus worker inbox send to event handling on the worker route. Includes waiting behind earlier calls. |
| `callbacks_s` | All verified callbacks divided by elapsed seconds for the host case, including callback returns and burst drains. |
| `p50_ns`, `p95_ns` | Nearest-rank latency over all callbacks, from immediately before the bridge call to SDK callback entry on the shared monotonic clock. Each parent broadcast has one start time. Worker calls have individual start times. |

The [allocator probes](../yinz-plugin-sdk/src/unit/delivery_probe.rs) count
successful Rust allocations including zeroed allocations and reallocations
at their full requested new size. Peaks measure maximum net growth in live
requested heap bytes within the window. They exclude prior live memory,
allocator overhead, stacks and non-Rust allocations. Concurrent capture
threads can affect those counts. Report serialization and file I/O run after
measurement. Queue and pipe waits can overlap CPU on other threads or in
other processes, so adding the columns cannot reconstruct callback latency.
