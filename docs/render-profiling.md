# Render benchmarks and live profiles

## Measure Kitty graphics

Run the [graphics benchmark](../yinz-server/benches/multi_pane_render.rs)
from the worktree root. Use `--test` for a quick check.

```sh
cargo x bench -- kitty_graphics --save-baseline before
# After changing the render path
cargo x bench -- kitty_graphics --baseline before
```

One 200×50 pane with 8×16-pixel cells alternates between two 800×480
RGB images. Each iteration deletes the old image and transmits the next
in 4096-byte base64 chunks. Startup checks both images reach the output.

| Measurement | Timed work | Throughput counts |
| --- | --- | --- |
| `ingest` | Parse input and update the grid | Input bytes |
| `frame` | Ingest, render and serialize | Input bytes |
| `render_only` | Render and serialize | Serialized bytes |

## Profile a live session

For IPC, queue growth and terminal writes, build an optimized binary
with symbols in this worktree.

```sh
CARGO_PROFILE_RELEASE_DEBUG=line-tables-only \
CARGO_PROFILE_RELEASE_STRIP=none cargo x build --release
```

Use `target/release/yinz` with one pane and one demo. Keep terminal size,
configuration and software versions fixed. Collect three **unprofiled**
runs before and after the change. Choose a fresh filename for each.

```sh
results=$(mktemp -d)
/usr/bin/time -p notcurses-demo -c -J "$results/before-1.json"
```

Record Git revision, working tree changes, terminal size and versions,
completion and elapsed time. If a client disconnects while the demo keeps
running, record time to disconnect separately.

For a separate profiling run, find the session's server (`--server`) and
client PIDs with `ps -eo pid,ppid,args | rg yinz`. Substitute them below.
Start just before the graphics-heavy interval.

```sh
profiles=$(mktemp -d)
bash scripts/profile-render.sh 12345 12346 "$profiles/before" 30
samply load "$profiles/before/server.json.gz"
samply load "$profiles/before/client.json.gz"
```

The [script](../scripts/profile-render.sh) captures both processes at
once. Open each profile separately. Compare parsing, rendering, serialization
and socket delivery with client writes. Context-switch markers distinguish
CPU work from blocked I/O. `resources.txt` samples CPU and RSS each second.
Use fresh processes for Linux lifetime peak RSS (`VmHWM`).

For attachment failures, check `server.log`, `client.log` and Linux
`kernel.perf_event_paranoid`. Look for `output pressure:` events in
`${TMPDIR:-/tmp}/yinz-$(id -u)/yinz-log/yinz.log`. At 16 MiB the log
rotates into `yinz.log.old.0`.
