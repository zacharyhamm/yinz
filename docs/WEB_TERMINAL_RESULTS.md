# Web terminal compatibility and costs

Verification for #1465 and #1469 on Linux x86-64, Ryzen AI Max+ 395,
Rust 1.100.1 (workspace test profile), Node 26.15.1 and Playwright
1.64.1 with Firefox 157.0. The production code under test was
`1828cd699e16044dfbf95750cf7848878b99cdd6`. All panes and credentials
were disposable. See the [protocol](WEB.md#terminal-socket).

## Live sockets

[The browser driver](../yinz-builtins/src/unit/web/browser/terminal-live.mjs)
mounted the installed TermPanel in Firefox, signed in to a native listener
and observed the browser's WebSocket events. The builtin plugin ran from the
rebuilt binary. One target was a scripted local shell on a real PTY. The
other used session IPC to a second server with a simulated PTY. Both
published synthetic agent identities. No socket messages were mocked.

| Browser / server | Target | Attach | ANSI burst | Refresh with `after` |
|---|---|---|---|---|
| Current / current | Local and peer | Binary | Binary | Binary |
| Current / pre-#1467 | Local and peer | Text | Text | Text |
| Cached pre-#1468 / current | Local and peer | Text | Text | Text |

The current client sent exactly one hint on both connections. The cached
module sent none. Each admission granted input, and subsequent frames
omitted the grant. The bytes delivered to xterm matched the entire scripted
burst, including the trailing CRLF. The resumed hello used the last cursor
and admission confirmed it. Disabling WebSocket in each pairing produced
the same local output via HTTP polling.

The production HTTP test separately exercised multipart text and binary
output and a guarded input refusal on the scripted shell. The listener sent
a text error and the shell received nothing. Native socket tests with a
scripted backend covered true, false, missing and non-boolean grants, denied
admission, ordered writes and update quiescence. We observed `1001` on
listener shutdown. The socket validity check can also close with `1013`
if it observes the update first. After rebind the same login resumed with
the previous cursor, received the next binary delta and recorded one copy
of the pre-update write. This exercises the listener lifecycle without a
binary upgrade on a user's session.

## Controlled Firefox replay

The phone suite uses native login and installed assets with intercepted
agent routes and WebSockets. The stream scenario checked a withheld xterm
callback, rollover, malformed output, error handling and no replay of
uncertain input. False or absent grants routed writes through HTTP. The
390px light scenario exercised polling after a stream refusal (4403).
The desktop rollover scenario sent held typing once after a successful
resume and discarded it when the new stream failed or stalled.

The paired replay scenario interrupted a multipart snapshot mid-UTF-8
character with its write pending. Both encodings resumed at `part:1`,
finished the character and held input until empty settlement at `old:1`.
A replacement snapshot for that stale cursor resized 80×24 to 90×30.
Split SGR and UTF-8 sequences produced identical write bytes, buffer lines,
green foreground, xterm cursor (2, 1) and final resume cursor `new:2`.
Pane tests independently cover native snapshot generation and invalidation.

## Message sizes

The [measurement test](../yinz-web/src/unit/terminal_socket.rs) encoded
identical 80×24 frames of ASCII `x` with eight-byte cursors. The first three
cases are live deltas. The multipart case sums two 64 KiB parts and an
empty settling message, with `input: true` only on admission. Metadata
includes the entire JSON envelope except the base64 characters in text
mode. The total sums data, metadata and prefix. All columns are bytes.

| Workload | Format | Raw | Data | Metadata | Prefix | Message total | Estimated WS framing |
|---|---|---:|---:|---:|---:|---:|---:|
| Echo | Text | 1 | 4 | 164 | 0 | 168 | 4 |
| Echo | Binary | 1 | 1 | 154 | 4 | 159 | 4 |
| 1 KiB | Text | 1,024 | 1,368 | 164 | 0 | 1,532 | 4 |
| 1 KiB | Binary | 1,024 | 1,024 | 154 | 4 | 1,182 | 4 |
| 64 KiB | Text | 65,536 | 87,384 | 164 | 0 | 87,548 | 10 |
| 64 KiB | Binary | 65,536 | 65,536 | 154 | 4 | 65,694 | 10 |
| Multipart | Text | 131,072 | 174,768 | 503 | 0 | 175,271 | 24 |
| Multipart | Binary | 131,072 | 131,072 | 473 | 12 | 131,557 | 24 |

At 64 KiB the data saves 21,848 bytes and the whole message saves 21,854
(25.0%). Framing assumes one unmasked, uncompressed server frame per
message. No packet capture was used. TCP, TLS, IP and handshakes are excluded.

## Processing time

Each cell gives text / binary medians from the same run. One warmup round
preceded nine measured rounds with alternating format order. Rust timed
`Output::encode` on prebuilt frames in batches of 1,024 for small payloads
and 16 for large ones. [Firefox](../yinz-builtins/src/unit/web/browser/terminal-measure.mjs)
timed the resulting messages in batches of 8,192 and 256 respectively,
with timer precision reduction disabled for the isolated page. Decode
includes JSON and the text client's `atob` and byte conversion or the
binary client's header validation and byte view.

| Workload | Encode (µs) | Decode (µs) | Decode through xterm completion (ms) |
|---|---:|---:|---:|
| Echo | 2.11 / 1.47 | 0.56 / 1.14 | 4.14 / 4.16 |
| 1 KiB | 7.40 / 1.51 | 11.71 / 1.23 | 4.76 / 4.22 |
| 64 KiB | 332.37 / 2.20 | 601.25 / 1.02 | 7.40 / 6.98 |
| Multipart | 660.38 / 5.90 | 1,200.39 / 3.98 | 14.72 / 13.96 |

The last column measures one workload per fresh vendored xterm instance,
including snapshot reset/resize and sequential writes through callback
completion. It includes scheduling and excludes DOM layout, paint, network,
plugin, IPC and the test harness's stdin transport. Small timing differences
can vary across runs. Binary decoding cost more for the single byte. Larger
messages saved substantial conversion time, with a smaller effect on write
completion. These development-build observations do not predict production latency.

Local live reads retain raw bytes until socket encoding. Binary still
serializes the header as JSON. Plugin admission, HTTP polling, legacy text
and peer `AgentControlJson` IPC still serialize terminal data as base64
in JSON. Hello, errors and input remain JSON text, including base64 for
byte input. The measurement isolates the final encoding step.

## Reproduction and focused results

Run from this worktree with its own target directory. The fixtures install
matching builtin assets into private temporary directories on each run.
[Browser prerequisites and filters](PLUGIN_TESTING.md#builtin-web-app)
apply. All commands below passed. The two socket filters select the same
21 tests. The production HTTP result covers both #1466 and #1467.

```sh
cargo x build
# For #1466 the commands passed 2, 2, 23, 1, 10, 4, 21 and 1 tests respectively
cargo x test -p yinz-agent-types -E 'test(terminal_frame)'
cargo x test -p yinz-ipc -E 'test(terminal_frame) or test(web_peer_guarded_agent_control_roundtrip)'
cargo x test -p yinz-panes -E 'test(web_terminal_) or test(theme_job_markers_)'
cargo x test -p yinz -E 'test(killed_provider_leaves_shell_status_prompt_and_web_snapshot_readable)'
cargo x test -p yinz-agent-control -p yinz-screen -E 'test(terminal_waits_hold_until_output_deadline_or_target_change) or test(web_terminal_)'
cargo x test -p yinz-plugin-host -p yinz-server -E 'test(web_terminal_) or test(terminal_stream_) or test(web_backend_opens_native_terminals)'
cargo x test -p yinz-web -E 'test(terminal_socket)'
cargo x integration-test -E 'test(web_builtin_production_http)' -j 16
# For #1467 all 21 passed
cargo x test -p yinz-web -E 'test(terminal_socket::tests::)'
# For #1468 all 60 Node tests and one scenario per Firefox selection passed
node --test yinz-builtins/src/unit/web/api.test.mjs
npm ci --prefix yinz-builtins/src/unit/web/browser --ignore-scripts --no-audit --no-fund
env PLAYWRIGHT_BROWSERS_PATH=target/web-browser node yinz-builtins/src/unit/web/browser/node_modules/playwright/cli.js install firefox
env PLAYWRIGHT_BROWSERS_PATH=target/web-browser 'YINZ_WEB_BROWSER_FILTER=interactive terminal stream' YINZ_WEB_BROWSER_EXPECT=1 cargo x integration-test --run-ignored only -E 'test(=web::web_builtin_browser_phone_flows)' -j 16 --no-tests fail
env PLAYWRIGHT_BROWSERS_PATH=target/web-browser 'YINZ_WEB_BROWSER_FILTER=interactive terminal 390px light' YINZ_WEB_BROWSER_EXPECT=1 cargo x integration-test --run-ignored only -E 'test(=web::web_builtin_browser_phone_flows)' -j 16 --no-tests fail
# For #1469 the rollover, paired replay, live test and measurement passed
env PLAYWRIGHT_BROWSERS_PATH=target/web-browser 'YINZ_WEB_BROWSER_FILTER=Term keeps typing only across a rollover that works' YINZ_WEB_BROWSER_EXPECT=1 cargo x integration-test --run-ignored only -E 'test(=web::web_builtin_browser_phone_flows)' -j 16 --no-tests fail
env PLAYWRIGHT_BROWSERS_PATH=target/web-browser 'YINZ_WEB_BROWSER_FILTER=terminal replay parity' YINZ_WEB_BROWSER_EXPECT=1 cargo x integration-test --run-ignored only -E 'test(=web::web_builtin_browser_phone_flows)' -j 16 --no-tests fail
env PLAYWRIGHT_BROWSERS_PATH=target/web-browser cargo x integration-test --run-ignored only -E 'test(=web::web_terminal_live_browser)' --no-capture -j 16 --no-tests fail
env PLAYWRIGHT_BROWSERS_PATH=target/web-browser cargo x test -p yinz-web --run-ignored only -E 'test(measure_terminal_output)' --no-capture --no-tests fail
```

For the cached client, stage just the older module. This was the only
production asset changed by #1468.

```sh
git show db1104c8119c470c5a52674583926e420d299caa:yinz-builtins/assets/plugins/web/static/views/term.js > target/cached-term.js
env YINZ_WEB_CACHED_TERM=target/cached-term.js PLAYWRIGHT_BROWSERS_PATH=target/web-browser cargo x integration-test --run-ignored only -E 'test(=web::web_terminal_live_browser)' --no-capture -j 16 --no-tests fail
```

For the legacy listener, use a clean disposable checkout of this change
with the same browser setup. Temporarily take only
`yinz-web/src/service.rs` and `yinz-web/src/terminal_socket.rs` from
`118141ebe0eeb74419c5403a9204b606bc5fcc8e` using local Git. These are
the two production files changed by #1467. The following command rebuilds
the server with those sources and asserts text responses. Restore both
files from the current revision and rebuild before further checks.

```sh
env YINZ_WEB_LEGACY_SERVER=1 PLAYWRIGHT_BROWSERS_PATH=target/web-browser cargo x integration-test --run-ignored only -E 'test(=web::web_terminal_live_browser)' --no-capture -j 16 --no-tests fail
```
