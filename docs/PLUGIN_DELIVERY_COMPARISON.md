# Plugin delivery comparison

With individual message negotiation, the default Postcard path sent
55% fewer event bytes than either JSON path. Across three matched rounds
it used less encode and decode CPU in all 40 cases by case median.
Larger structured events benefited most. Small inputs used more memory.
The [compatibility checks](PLUGIN_POSTCARD.md#compatibility-checks) also
passed, including the released host and SDK in both directions, reload
back to JSON and the independent Python binary peers.

## Results for #1470

The [360 measured rows](plugin-delivery-messages.csv) use the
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
| Host allocations | 2,850,646 | 2,850,639 | 539,695 |
| Host allocated bytes | 828,154,125 | 828,060,584 | 317,109,115 |
| Host peak live growth, bytes | 1,768,747 | 1,768,753 | 1,141,533 |
| SDK allocations | 2,395,952 | 2,396,077 | 186,626 |
| SDK allocated bytes | 661,786,059 | 661,787,684 | 158,480,927 |
| SDK peak dispatch growth, bytes | 395,243 | 395,243 | 98,064 |
| Host encode CPU, ms | 2,289 | 2,380 | 608 |
| SDK decode CPU, ms | 1,507 | 1,617 | 487 |
| Host send wall time, ms | 40.2 | 41.6 | 40.7 |
| SDK pipe read wall time, ms | 14.7 | 15.3 | 13.8 |
| Executor and inbox wait, ms | 15,049 | 15,821 | 5,553 |
| Estimated callbacks/s | 1,693 | 1,616 | 4,292 |
| Typical case p50, ms | 3.22 | 3.35 | 1.90 |
| Typical case p95, ms | 6.13 | 6.10 | 3.60 |

Across the 40 matched cases, the median change from forced JSON was
+57% throughput, −41% p50 and −37% p95. Relative to original JSON it was
+52%, −37% and −35% respectively. These are medians of per-case ratios.
For one parent, the p95 for 32 panes fell from 21.60 ms with forced JSON
to 3.64 ms. For 16 KiB pane output it fell from 5.61 to 3.95 ms.

### Regressions and limits

- For all four input cases, SDK peak heap growth rose from 197 to 1,145
  bytes and SDK allocated bytes rose to about 4.2× the JSON totals.
  Host allocated bytes rose 10–17%. With two parents, throughput fell
  2.1% against forced JSON and p95 rose 2.4%. Against original JSON,
  one parent lost 4.2% throughput and p95 rose 7%. The SDK allocation
  count tied original JSON for one worker.
- With 26 bindings, the host allocated 9–10% more bytes than forced JSON
  and used up to 13% more peak heap. With separate bindings, both peers
  saved memory. Host send and SDK read times varied in both directions,
  rising by 48% and 49% for one worker with 26 bindings. Waits overlap
  each other and CPU across callbacks.
- Forced JSON retained the original wire sizes. Its overall rate fell
  4.5% and decode CPU rose 7.3%. For 64-byte pane output, throughput
  fell 18% with two parents and p95 rose 30% with one. Three runs cannot
  isolate causes or resolve small timing differences.
- The [earlier #1502 runs](plugin-delivery-comparison.csv) used the
  original 22-ID offer. The event byte total stayed the same. Median
  host allocations rose from 524,719 to 539,695 and SDK allocations
  from 181,633 to 186,626. These runs were made separately, so timing
  differences between the two binary profiles are inconclusive.
- Startup costs grow with the registry. The frozen offer and selection
  payloads grew from 5,207 and 5,380 bytes to 128,613 and 138,045 bytes
  per pipe. Each parent and worker negotiates once per generation.
- These are instrumented, unoptimized Linux builds. The probes count
  requested Rust heap bytes and exclude resident baseline memory, stacks
  and allocator overhead. Rates include drains and replies. Wire size and
  codec CPU cover outgoing event delivery only. Startup latency, event production
  and optimized or macOS performance remain unmeasured.

## Reproduce

Run in a clean checkout on Linux or macOS with the
[build tools](../README.md#from-source), cargo-nextest and the original
Git object available locally. The measurements used Linux 7.4.0-aurora26
on an aarch64 Apple M5 Pro, rustc 1.101.0, cargo-nextest 0.9.154,
unoptimized test and dev profiles with debug info and the counting
allocator in both processes. Keep the machine otherwise idle.

The original host and runner at `44381029f8c827f1def843efdb84761b84187791`
speak only JSON v1. For the current pair use
`af2f0bf80a085d705e61ea514dad08ef1101b238` with the
[per-generation assertions](../yinz-plugin-host/src/unit/delivery_baseline.rs).
The measured sources differed from that commit only by a policy comment.
Each tree builds its own binaries in its own real `target/`. Cache both
trees' dependencies before measuring offline. Run these Bash commands
from the root, using a fresh archive directory.

```bash
set -euo pipefail
mkdir -p target
original=$(mktemp -d "$PWD/target/json-44381029f.XXXXXX")
git archive 44381029f8c827f1def843efdb84761b84187791 | tar -x -C "$original"
measure_delivery() (
    variant=$1 round=$2
    unset YINZ_TEST_PLUGIN_POSTCARD YINZ_PLUGIN_FORCE_JSON
    log="$PWD/target/delivery-$variant-$round.log"
    if [[ $variant == original ]]; then cd "$original"; fi
    if [[ $variant != postcard ]]; then export YINZ_PLUGIN_FORCE_JSON=1; fi
    env CARGO_NET_OFFLINE=true \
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
the [selection](../yinz-plugin-protocol/src/unit/postcard/messages.jsonl)
for all 1,066 IDs, including PaneUpdate 105 and 305 at revision 2 and
Timer 109 and 309 at revision 1. The test checks both generations before
timing and verifies the typed events, actor, counts, route and silence on
the other route before emitting each row. Reject a failed run even if
it printed rows.

Take the lines starting with `delivery,`, remove that prefix, keep one
header and prepend `variant,round` from the filename. Match rows by
`fixture,route,recipients` and check equal callback counts before comparing.
