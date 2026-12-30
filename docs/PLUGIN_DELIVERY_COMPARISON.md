# Plugin delivery comparison

Yinz now prefers Postcard when both peers agree. In three matched rounds
it reduced wire bytes, allocation counts and codec CPU on both sides
against both JSON paths in all 40 cases, comparing case medians.
Larger structured events benefited most. Small inputs used more memory.
The [compatibility checks](PLUGIN_POSTCARD.md#compatibility-checks) also
passed, including the released host and SDK in both directions, reload
back to JSON and the independent Python binary peers.

## Results for #1470

The [360 measured rows](plugin-delivery-comparison.csv) use the
[#1471 workloads and units](PLUGIN_DELIVERY_BASELINE.md#reading-the-csv).
Each column below is the median of three runs of 4,992 verified callbacks.
Sum the 40 rows within a run for totals, take the maximum for each peak,
and estimate the overall rate as 4,992 divided by the sum of
`callbacks / callbacks_s` (the individual rates are rounded down).
The two latency rows show the median across cases of each case's
three-run median. Each case has equal weight, regardless of event size.
The CSV gives the actual per-case percentiles.

| Metric | Original JSON | Current forced JSON | Postcard |
|---|---:|---:|---:|
| Call wire bytes | 44,959,771 | 44,959,771 | 20,088,069 |
| Host allocations | 2,850,633 | 2,850,639 | 524,719 |
| Host allocated bytes | 828,153,427 | 828,153,646 | 315,187,427 |
| Host peak live growth, bytes | 1,768,747 | 1,768,747 | 1,141,069 |
| SDK allocations | 2,396,041 | 2,396,040 | 181,633 |
| SDK allocated bytes | 661,787,242 | 661,787,203 | 157,562,386 |
| SDK peak dispatch growth, bytes | 395,243 | 395,243 | 97,880 |
| Host encode CPU, ms | 2,311 | 2,331 | 597 |
| SDK decode CPU, ms | 1,531 | 1,593 | 511 |
| Host send wall time, ms | 41.4 | 41.2 | 40.5 |
| SDK pipe read wall time, ms | 15.0 | 15.0 | 13.9 |
| Executor and inbox wait, ms | 15,311 | 15,546 | 5,539 |
| Estimated callbacks/s | 1,669 | 1,627 | 4,337 |
| Typical case p50, ms | 3.36 | 3.24 | 1.93 |
| Typical case p95, ms | 6.09 | 6.05 | 3.52 |

Across the 40 matched cases, the median change from forced JSON was
+48% throughput, −34% p50 and −35% p95. Relative to original JSON it was
+60%, −39% and −39% respectively. These are medians of per-case ratios.
For one parent, the p95 for 32 panes fell from 22.37 ms with forced JSON
to 3.45 ms. For 16 KiB pane output it fell from 6.27 to 3.59 ms.

### Regressions and limits

- In all four input cases, SDK peak heap growth rose from 197 to 1,115
  bytes, and total SDK bytes rose about 3.6× despite fewer allocations.
  Host allocated bytes rose 6–9%. With two workers the throughput gain
  was only 1.2% over forced JSON. In round three it fell to 16,704 from
  18,134 callbacks/s. Treat small timing differences as inconclusive.
- With 26 bindings the host allocated 9–10% more bytes and used up to
  12% more peak heap. With separate bindings, both peers saved memory.
  Pipe times varied in both directions, up to +24% for host send and
  +28% for SDK read. Waits overlap each other and CPU across callbacks.
- Current JSON retained the exact original wire sizes. Its overall rate
  fell 2.5% and decode CPU rose 4%. One worker with 26 bindings regressed
  16% in throughput and 23% in p95, while two parents with 16 KiB pane
  output improved 23% and 20%. Three runs cannot isolate the cause.
- These are instrumented, unoptimized Linux builds. The probes count
  requested Rust heap bytes and exclude resident baseline memory, stacks
  and allocator overhead. Rates include drains and replies. Wire size and
  codec CPU cover outgoing event delivery only. Startup, inventory exchange,
  real event production and optimized or macOS performance remain unmeasured.

## Reproduce

Run in a clean checkout on Linux or macOS with the
[build tools](../README.md#from-source), cargo-nextest and the original
Git object available locally. The measurements used Linux 7.4.0-aurora26
on an aarch64 Apple M5 Pro, rustc 1.101.0, cargo-nextest 0.9.154,
unoptimized test and dev profiles with debug info and the counting
allocator in both processes. Keep the machine otherwise idle.

The original host and runner at `44381029f8c827f1def843efdb84761b84187791`
speak only JSON v1. The current pair used `e6422333336690a4c24d7b2e4b588a22b6353062`
with the [per-generation assertions](../yinz-plugin-host/src/unit/delivery_baseline.rs)
added before changing the default. The same commands exercise both paths
after rollout. The old opt-in is inert on current builds. Each tree builds
its own binaries in its own real `target/`. Run these Bash commands from
the root, using a fresh archive directory.

```bash
set -euo pipefail
mkdir -p target
original=$(mktemp -d "$PWD/target/json-44381029f.XXXXXX")
git archive 44381029f8c827f1def843efdb84761b84187791 | tar -x -C "$original"
measure_delivery() (
    variant=$1 round=$2 force=1
    log="$PWD/target/delivery-$variant-$round.log"
    case "$variant" in
        original) cd "$original" ;;
        json) ;;
        postcard) force=0 ;;
    esac
    env YINZ_TEST_PLUGIN_POSTCARD=1 YINZ_PLUGIN_FORCE_JSON="$force" \
        cargo x test -- -p yinz-plugin-host --lib --run-ignored only \
        -E 'test(plugin_delivery_baseline)' --no-tests fail --no-capture >"$log" 2>&1
    test "$(grep -c '^delivery,' "$log")" = 41
)
for variant in original postcard json; do measure_delivery "$variant" warm; done
for variant in original json postcard; do measure_delivery "$variant" 1; done
for variant in json postcard original; do measure_delivery "$variant" 2; done
for variant in postcard original json; do measure_delivery "$variant" 3; done
```

Discard warm-ups. For each current run check the twelve `delivery peer`
lines (six parents and six workers across all setups). Forced JSON must
show `json/1` and no revisions. Postcard must show `yinz-postcard/1` and
the [selection](../yinz-plugin-protocol/src/unit/postcard/transcript.jsonl)
for all 22 IDs, including Update and Event 6, HostCall and HostReply 4
and Finished 2. The test checks both generations before timing and verifies
the typed events, actor, counts, route and silence on the other route
before emitting each row. Reject a failed run even if it printed rows.

Take the lines starting with `delivery,`, remove that prefix, keep one
header and prepend `variant,round` from the filename. Match rows by
`fixture,route,recipients` and check equal callback counts before comparing.
