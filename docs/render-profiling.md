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

### Native image animation

The animation group measures one 110×50 pane with 8×20-pixel cells or
one 320×90 pane with 16×32-pixel cells. It keeps one native viewer
attached with image upscaling and shared image parts enabled. Each
iteration updates the grid, serializes a native frame and acknowledges
it. Pixel updates alternate between two local RGBA files and include
reading and staging the pixels. Setup checks the placement, display
size and transferred pixels. Moving existing images should send only
placement changes.

```sh
cargo x bench -- kitty_animation --save-baseline before
# After changing the render path
cargo x bench -- kitty_animation --baseline before
```

| Measurement | Update | Displayed size |
| --- | --- | --- |
| `native_size` | Replace an 880×1000 image with explicit cell dimensions | 880×1000 |
| `upscale` | Replace a 616×700 image in the same placement | 880×1000 |
| `frame_edit` | Overwrite the current animation frame | 880×1000 |
| `native_5k` | Replace a 5120×2880 image | 5120×2880 |
| `upscale_5k` | Replace a 3584×2016 image | 5120×2880 |
| `tiled_5k` | Replace 600 separate 128×192 images in one synchronized frame | 5120×2880 |
| `move_tiles_5k` | Shift the same 600 images by one tile and back | 5120×2880 |

At 60 Hz, frames arrive 16.67 ms apart. The benchmark excludes the
render timer, socket transport, client and GPU. To check smoothness, also
run a fixed-rate producer in a native window. On Wayland, count new
`wl_surface.attach` buffers on the window surface over a steady interval
and check the 95th percentile and longest gap between submissions.
A producer's write rate can stay high while the window skips frames.
For a direct check, cycle through numbered solid colors at 60 Hz and
sample a vertical strip of the composited output on each refresh. Look
for skipped numbers, blank strips or two colors in the same strip. Use
an isolated display and exclude startup and shutdown from the count.

In a large pane, try Terminal Graphics Kit at a fixed resolution and
the notcurses demos with a repeatable random seed. Set `screensaver false`
in the test window's KDL configuration. After 60 seconds without input
the default screensaver can replace the visible workload while the
program continues to report frames.

```sh
tg bench --workload=motion --transport=shm --dynamic-resolution=off --duration=6 --json
notcurses-demo -c
```

Check the surface size and `scales` in the result. A compressed inline
transmission can have a small `pixel_share` even at full resolution. For
tiled workloads, also check a native recording for incomplete frames.
During full-surface replacement, the new images should cover the whole
surface each time. A viewer waiting for media may keep the preceding
complete frame. Count blank or partially replaced frames separately.
For notcurses, compare per-scene rates with the program's render and
write times. An inline 5000×2800 RGBA image alone sends about 71 MiB
of base64 through the PTY before accounting for control sequences.

## Measure Sixel animation

```sh
cargo x bench -- sixel_animation --save-baseline before
# After changing the render path
cargo x bench -- sixel_animation --baseline before
```

This measures parsing, grid updates and ANSI output for an 880×960
Sixel animation in a 110×50 pane. Each six-row band has three interleaved
colors. The two frames alternate in place and the benchmark checks the
encoded color planes before timing.

## Independent native frame compression

Run from the worktree root to print CSV for Zstandard levels -1, 1 and 3.

```sh
cargo bench -p yinz-terminal --bench native_compression
```

The [fixtures](../yinz-terminal/benches/native_compression/frames.rs) build
synthetic changes for a 100×30 terminal. Each sequence keeps its native client
state across calls to `Output::serialize_native` and acknowledges each frame.
Setup frames are excluded. Typing echoes one character per frame and moves
the visible shell cursor. The Codex and Claude examples model status updates
with occasional tool output and colored diffs. Scrolling sends a row shift
and a new log line. Repaints clear and redraw the whole log. Inline images
carry 128×128 RGBA tiles or fixed-seed noise. No session capture is needed.

Each CSV row groups one workload by raw frame size in bytes. Byte counts
are totals, savings are signed and `expanded` counts frames that grew.
Every frame must round-trip byte for byte at each level. The benchmark
reuses buffers and codec contexts without sharing history between frames.
It times encode and decode separately over repeated passes of at least
50 ms per direction, excluding fixture creation, serialization and verification.
Wall and process CPU times are means in microseconds per frame.

Only the `est_` columns model transmission. They use mean signed bytes
saved × 8 / bits per second at 128,000 and 512,000 bit/s. The last two
columns subtract measured encode plus decode CPU time from those estimates.
The model excludes transport framing, queuing, packet loss and round trips.

### Example and recommendation

Level 1 on Linux x86-64, Ryzen AI Max+ 395, rustc 1.100.1, Zstandard 1.6.0.
Times below are per frame. CPU includes both directions.

| Workload | Raw bytes per frame | Saved | CPU (µs) | Estimated ms saved at 128 kbit/s | At 512 kbit/s |
| --- | ---: | ---: | ---: | ---: | ---: |
| Typing | 117–118 | 32.72% | 2.58 | 2.41 | 0.60 |
| Codex status | 256–1023 | 70.56% | 2.99 | 16.77 | 4.19 |
| Codex with tool output | 1024–16383 | 82.75% | 4.42 | 57.20 | 14.30 |
| Claude status | 256–1023 | 77.04% | 3.93 | 32.41 | 8.10 |
| Claude with diff | 1024–16383 | 93.63% | 11.94 | 398.48 | 99.62 |
| Scroll | 2116 | 90.92% | 5.09 | 120.24 | 30.06 |
| Repaint | 60320 | 98.55% | 24.84 | 3715.15 | 928.79 |
| Tiles | ≥16384 | 98.50% | 42.38 | 4047.08 | 1011.77 |
| Noise | ≥16384 | −0.02% | 18.23 | −0.63 | −0.16 |

**Ship optional level 1 compression for slow links.** Level -1 used less
CPU but saved only 10.91% on typing. Level 3 saved 33.54%, just 32 bytes
more than level 1 across 33 keystrokes. Level 1 saved more bytes than
level 3 on both Codex workloads, scrolling, repaints and tiles.

Start at 117 raw bytes, the smallest tested typing frame. Moving to a
two-digit column adds one byte. Keep the raw frame unless compression
saves at least 16 bytes after any additional framing.
That margin buys 250 µs even at 512 kbit/s, above the largest mean codec
cost here. All eight noise frames grew by 10 bytes each at every level.
A raw fallback still pays the encode cost.

These are starting thresholds for the fixture rates. Validate them against
real traffic and slower CPUs before extending the policy to faster links.

### Compare native frames over QUIC

A native viewer offers compression when its prepared forward uses QUIC.
Both peers must agree on that connection. An outage that preserves the
stream keeps the agreement. A replacement forward negotiates again.
Local connections, SSH fallback and forwards of unknown type stay raw.

Each eligible frame uses Zstandard level 1 with a checksum. The 16-byte
savings test includes the 14-byte header. The ACK window counts the
transmitted payload and the writer queue charges the original allocation.

Run the comparison alone so the process CPU clock covers one workload.

```sh
cargo x test -p yinz -E 'test(quic_render_compression_slow_link)' --run-ignored only --no-tests fail --no-capture -j 1
```

The fixture sends 12 keys through loopback QUIC endpoints with a 1 Mbit/s
downstream limit. Each key produces a row update or a full repaint of a
repetitive 80×24 grid. It reports UDP payload bytes in both directions,
process CPU time including both endpoints and the link simulator, and
latency from key send through application to the native terminal state.
It excludes display presentation. The synthetic grid favors compression.
Use the workload breakdown above for less repetitive content.

## Profile a live session

For IPC, queue growth and terminal writes, build an optimized binary
with symbols in this worktree.

```sh
CARGO_PROFILE_RELEASE_DEBUG=line-tables-only \
CARGO_PROFILE_RELEASE_STRIP=none cargo x build --release
```

To check for native window freezes, choose an unused session name and
open a GPU window.

```sh
target/release/yinz terminal --create perf-demo
```

For a separate run profiling IPC and writes to your usual terminal,
start `target/release/yinz` without the `terminal` subcommand.

Start with one pane. For scaling tests, start one demo per pane together
and time the run until the last one finishes.
Keep the size of each pane, configuration and software versions fixed.
Collect three **unprofiled** runs per layout before and after the change.

```sh
/usr/bin/time -p notcurses-demo -c
```

Record Git revision, working tree changes, terminal size and versions,
exit status and elapsed time. Check that the client displays the final
prompt in every pane. A demo can finish while the window is frozen.
Record time to freeze or disconnect separately. Avoid `-J` on notcurses
3.0.7, where writing the JSON summary can report invalid counts or crash
the demo at exit.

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
