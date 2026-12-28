---
name: bench
description: Run yinz's render-throughput benchmarks (cargo x bench) and compare against a saved baseline. Use when the user wants to benchmark, measure render performance, or check for perf regressions in the render path.
---

Use [the render benchmark](../../../yinz-server/benches/multi_pane_render.rs)
to compare revisions on one machine. Run both commands in the same
worktree so Criterion can read the saved baseline.

```sh
cargo x bench -- --save-baseline main  # before the change
cargo x bench -- --baseline main       # after the change
```

Use the same filter for both runs to narrow the workload, for example
`cargo x bench -- frame/plain_text --save-baseline main`.

- `frame` measures parsing, diffing and serialization for 1, 2, 4, 8 or 16
  panes. `ingest` isolates parsing and grid updates. `render_only` excludes ingest.
- `panel` and `panel_text` cover compositing. For `kitty_graphics` and live
  profiling see [render profiling](../../../docs/render-profiling.md).

The first run builds an optimized server. CI and unit tests skip benchmarks.
