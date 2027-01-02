# Remote sessions over SSH

See [Remote sessions and panes](features/remote.md) for everyday commands,
including how to run one pane on a different host.

## Setup

Yinz checks the executable, client/server contract and SSH bootstrap
versions. [Verify passwordless SSH access](features/remote.md#prepare-the-connection)
and enable Unix socket forwarding (`AllowStreamLocalForwarding yes`) on
the server. Set aliases, ports, keys and jump hosts in `~/.ssh/config`.

```sshconfig
Host build-box
    HostName build.example.com
    User developer
    Port 2222
    IdentityFile ~/.ssh/id_ed25519
    ProxyJump gateway.example.com
```

## Native window

`--remote HOST` works before or after `terminal`. See
[connection commands](features/remote.md#find-create-and-switch-sessions)
for session selection. Discovery errors never trigger creation. Headless
and duration-limited launches exit on ambiguous choices and skip saving
hosts. With any host remembered, bare `yinz terminal` and `yinz attach`
open a picker even with one local session.

To forget a host, run `yinz setup --check` and edit `remote-hosts.json`
under **CACHE DIR**. Remove the destination from the JSON array of strings
or delete the file to forget all hosts. Invalid JSON disables reads and
writes until corrected. Reattaching adds the host again. Saved
[bookmarks](native-terminal.md#session-bookmarks-and-switching) remain
usable even after you clear the host cache.

## Configuration and session switching

The host supplies session settings, layouts, plugins and working directories.
`--config` and `--config-dir` select local client settings. Remote attach
rejects local session options such as layout and data directory overrides,
`--index`, `--create-background` and `--force-run-commands`.
To tell hosts apart in fullscreen, set [a background image for each
SSH destination](native-terminal.md#background-image) on the window's machine.

- **Switch session…** can move to another machine. On failure, the palette
  stays open and refreshes. **Not confirmed** entries need another reply
  before you can select them. A cancelled switch may leave a newly created
  session running.
- **Find tab…** and **Find pane…** stay on the current host. If an older
  server cannot confirm the target, use **Switch session…**.
- A named `SwitchSession` or `yinz action switch-session` stays on the
  current host and may create or restore the target. Omit layout and
  directory overrides. A native window can resume a connected bookmark
  immediately. Ctrl+Shift+1 can start the local session on the client.
  Other numbered shortcuts require a running session.

Local builds with the same client/server contract version share a socket
directory. Cross-machine switching requires a client with session request
support. Headless, recording and duration-limited native runs lack it.

## CLI commands

For [session commands](features/remote.md#target-a-remote-session), name
the remote session explicitly or connect to the only running session.
The local shell's session and pane identity never select a remote target.

| Resolved on | Inputs |
| --- | --- |
| Client | stdin, request JSON, prompt and configuration files, layouts from `layout_dir`, relative or `~` plugin locations in those layouts |
| Session host | Working directories, edited files and direct plugin locations |
| Pane host | Program and working directory selected by `--remote-host` |

`switch-session --layout` sends only the layout text, omitting any
sibling swap layout file. To spawn an agent on a remote session host,
give an absolute `--cwd` or a project registered there. A separate
[pane host](features/remote.md#launch-a-remote-agent) has stricter rules.

`--remote` also covers session administration, running plugins and logs,
agent control, archive queries and data operations except `data index-archive`.
Commands affecting every session ask locally unless given `--yes`.
Setup, skills, hook installation and plugin installation reject `--remote`.
`set-password` and `web status` always run locally. See the
[command routing table](../src/remote_commands.rs).

## Transport

### The SSH mark

Hover over 🌐 beside the host in the tab or compact bar to see **QUIC**
or **SSH only** and [echo prediction](native-terminal.md#predictive-echo).
This is per client. Running Yinz locally inside an SSH shell has no mark.
Narrow bars and older builds may omit details. Hover requires
`mouse_hover_bars` or, for the compact bar, `mouse_hover_plugins`.

On QUIC, keep the pointer on 🌐 to see live measurements for your window.
These readings require an interactive window opened without `--record` or
`--duration-secs`.

**RTT** is the smoothed round-trip time from the local helper to the remote
relay. **Min** is the shortest round trip seen on this path. **Loss** is
the percentage of outgoing QUIC packets declared lost, with the cumulative
lost and sent counts in parentheses. These numbers exclude time spent
processing input in the remote application. The helper samples existing
traffic about once a second on an active connection. No extra probes are
needed. If space is tight, the bar gives RTT priority.

### Compression

Each SSH attachment owns a separate foreground forward and private socket.
Yinz disables multiplexing and requests compression even if your SSH config
says `Compression no`. The host can refuse it. Yinz leaves compression for
short bootstrap commands and individual remote panes to SSH.

### QUIC tunnel

Only native windows support QUIC. Set these options on the machine displaying
the window. It reuses them on reconnect and update restart.

```kdl
terminal {
    remote_transport "quic"
    quic_keep_alive_ms 5000
}
```

SSH still authenticates the user, prepares the session and starts
`yinz remote-relay`. The local `yinz remote-tunnel` helper connects to that
relay over UDP. Each side accepts only the one-time certificate whose
fingerprint arrived over SSH. After a successful probe, SSH exits.
The tunnel can resume across address changes. It has no compression.

Allow UDP ports **60000–61000** to the host. The relay takes the first free
port on the address where SSH arrived. It can bind all addresses of that
family if that address is nonlocal, or all addresses if none was reported.
It accepts one client and exits after 30 seconds without an initial
connection or 10 minutes without contact once connected.

`quic_keep_alive_ms` accepts integers from 500 to 30000 (default 5000).
A shorter interval sends more idle traffic and detects outages sooner.
Older relays that lack interval negotiation use 500 ms.

The window falls back to the same session over SSH if `ssh -G` fails, the
name cannot be resolved locally, the relay command or a free port is
unavailable, or UDP fails to connect in three seconds. It tries QUIC again
on each reconnect. Other failures do not trigger fallback. A certificate
mismatch stops recovery.

#### Which transport is active

Check [the SSH mark](#the-ssh-mark) or search the local client log
(`${TMPDIR:-/tmp}/yinz-$(id -u)/yinz-log/yinz.log`) for these messages.

```text
Attached to HOST through a QUIC tunnel to ADDRESS:PORT
Attaching to HOST through SSH forwarding instead of the QUIC tunnel: REASON
```

A running `remote-tunnel` process also identifies the relay with `--relay`.
The host runs `remote-relay --detached`.

#### Hosts behind ProxyJump

The window sends UDP directly to the locally resolved SSH `HostName`.
Neither `ProxyJump` nor `ProxyCommand` carries it. Private addresses may
reach the wrong machine. Use the default `remote_transport "ssh"` for
hosts reachable only through a jump host. To isolate that setting, run
`yinz --config-dir DIR terminal --remote HOST` with a separate
`DIR/config.kdl`. A standalone `--config FILE` still loads `config.d`
overrides.

#### When the tunnel goes silent

**Wait before typing.** After one keep-alive interval plus 2.5 seconds
(7.5 seconds by default), the window warns **No contact**. The session
remains active and receives queued input if the tunnel resumes. Esc also
goes to the session, even during a switch. A switch, window close or new
connection can lose unsent input.

After about 10 minutes, or sooner if a write stalls for three seconds,
[reconnection](#disconnects-and-errors) replaces the notice. To reconnect
manually, close the window and run `yinz terminal --remote HOST SESSION`.
If the relay misses the close, it may count the old client for sizing
and block session updates for up to 10 minutes.

#### When the machine sleeps

An SSH window reconnects on wake. QUIC tries to resume the tunnel.
Time asleep counts toward the 10-minute limit. Wait for **Checking
connection…** or **No contact** to clear before typing.

### Tailscale

Use a tailnet name for HOST. Check reachability with `tailscale ping HOST`
and allow SSH and UDP 60000–61000 in the applicable tailnet policy for
QUIC. If SSH needs browser reauthentication, complete it with `ssh HOST`
first. An always-check policy is incompatible with Yinz's multiple
noninteractive connections. For Tailscale SSH check the
[Unix socket forwarding advisory](https://tailscale.com/security-bulletins#ts-2026-014)
before enabling forwarding.

## Disconnects and errors

After the first render, interactive clients reconnect to the latest
session name. Even with `--create`, retries require a running session.
A native window switches to another live bookmark first if possible.
Headless and duration-limited windows exit on loss. See
[outage controls](features/remote.md#keep-working-through-an-outage).

SSH can take 60 seconds to detect silence. The first retry is immediate.
Delays then double from one second with ±20% jitter up to 30 seconds.
Each attempt has 30 seconds to finish. One healthy minute resets the
delay. Network and unknown SSH failures retry indefinitely. Confirmed
authentication, host key, version, installation, forwarding permission
and missing session errors stop retries.

### Remote panes that are still connecting

A new `--remote-host` pane queues input until it first connects. Other
panes stay usable.

### Remote panes after a lost connection

A disconnected pane drops new input. It retries after 250 ms, backing
off to 10 seconds between attempts. The command never reruns.

The host broker finds surviving supervisors through their control sockets.
Check that `YINZ_SOCKET_DIR` is writable and short enough if startup fails.
For startup failures, rejected connections, pane reclamation, recovery
errors and panics, check the broker log on the remote host at
`${TMPDIR:-/tmp}/yinz-$(id -u)/yinz-log/pty-broker-v<N>-<key>.log`.
If startup times out, `ensure` gives the exact log path. Each socket has
its own log. Use the protocol version from `pty-broker-v<N>.sock` for
`<N>`. The key is the first 24 lowercase hex digits of the SHA-256 hash
of the absolute socket path, without a trailing newline.
At 16 MiB the log rotates to the same name with `.old.0` appended. Both
files are owner-only. The broker can still serve panes if it cannot open the log.

The `ensure` readiness check connects and closes before the handshake.
The warning `peer closed before saying hello` can come from this check
even when startup succeeded. On its own, it does not indicate a failed pane.

A broker crash may lose buffered output. After a disconnect, check the
pane's warning about input that may have been lost before resending.
If only input is uncertain and a redraw clears the warning, press
`Ctrl+o`, then `n` to read it in [notification history](features/configuration.md#act-on-notifications-and-return-to-work).

To recover a closed pane, run these commands in the destination session.
Use the full token from the list. Listing does not extend the 30-minute
deadline for unowned processes.

```sh
yinz pty-host list --host HOST
yinz pty-host adopt --host HOST TOKEN
```

Adoption checks the previous owner and can take over after 15 seconds
without a reply, or a few minutes if output is stuck on its link. The old
pane stops reconnecting when it learns of adoption. If the list is
incomplete, retry before starting another job. Supervisors from v0.1.2 and
v0.1.3 lack broker tokens and their own expiry. If recovery fails, open a
session on the host and use `yinz pty-host list` and
`yinz pty-host adopt ID` locally.

### Errors

| Error | Action |
| --- | --- |
| Compatibility mismatch | Install matching Yinz versions on both machines. Check the reported contract and bootstrap versions. |
| Authentication or host-key failure | Verify `ssh HOST yinz --version` with the same account and SSH configuration. |
| `timed out waiting for the bootstrap ssh` | SSH did not finish in time. Run `ssh HOST yinz --version` in a terminal to see what it waits for. If it shows a URL, complete the [Tailscale check](#tailscale). |
| Remote Yinz missing | Add the remote Yinz installation to the noninteractive SSH command's `PATH`. |
| Session missing | Check the name. To explicitly create or resurrect it, start a new attachment with `--create`. |
| Session unresponsive | Inspect the server on the remote host. Yinz will not replace its socket. |
| Forwarding failure | Check `AllowStreamLocalForwarding`, SSH key restrictions, and access to the remote session socket. |
| Invalid endpoint response | Remove stdout output from noninteractive shell startup files. The bootstrap command must return only JSON. |

## Verification

Build the Docker SSH fixture in this worktree before selecting a test.

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact remote_client_ssh::remote_client_reconnects_after_repeated_network_cuts
cargo x remote-test --test -- --exact quic_tunnel_ssh::a_stream_survives_a_cut_longer_than_ssh_keepalive_and_a_new_client_address
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::quic_create_attach_detach_and_reattach
```

Use `cargo x remote-test --build --update-fixtures` for sequential update
and native switch tests. For instance, run
`cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::local_then_remote`.

### Slow links

Test QUIC recovery on loopback without Docker. Allow six minutes for a
five-minute outage and 600 simulated cuts on lossy links.

```sh
cargo x test -p yinz-tunnel --run-ignored only --no-tests fail --no-capture \
  -E 'test(real_five_minute_cut_resumes_within_two_seconds) + test(lossy_profile_recovery_times)'
```

The SSH fixture shapes TCP and UDP traffic in both directions on the
remote container's network interface.

| Profile | Round trip | Loss each way | Rate each way |
|---|---|---|---|
| `Clean` | unshaped | none | unshaped |
| `Rtt150` | 150 ms | 1% | 512 kbit/s |
| `Rtt500` | 500 ms | 5% | 128 kbit/s |
| `Hotel` | 160 ms nominal | 0.5% | 10 Mbit/s |
| `Zeus` | 200 ms nominal | 2% | 5 Mbit/s |
| `Cut` | none | 100% | none |

`Hotel` models hotel Wi-Fi with 80 ms delay and 20 ms jitter each way.
`Zeus` is synthetic. Only ping was measured on Zeus. In each direction
the fixture applies 100 ms delay with 30 ms jitter, 2% random loss and
a 5 Mbit/s limit. Jitter can reorder packets. The loss probe tracks
individual echoes and the rate probe uses arrival times.

Rates include the Ethernet header. `Cut` drops packets silently and leaves
connections open. Disabling the Toxiproxy entry, as `with_link_down` does, closes
them instead.

Use `yinz_test_support::remote_link` to change the profile during a test.

```rust
let mut link = LinkProfile::apply(&repo_root(), Profile::Rtt150)?;
link.set(Profile::Cut)?; // in place, without passing through a clean link
drop(link); // clean again; also after a panic or a killed test process
```

`with_link_profile(root, profile, |link| ...)` is the closure form. The fixture
has one link, so these tests must run one at a time.

Use `cargo x remote-test --test -- link_profiles_ssh::` to verify the
profiles. For interactive latency, select
`tests::native_pacing_ssh::sequential_ssh::ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds`
with `--exact`.

Route new TCP ports through Toxiproxy and UDP ports through `link-relay`.
Publishing directly on `remote` bypasses shaping under rootless Podman.
Reserve UDP ports 60000–60003, 2230–2233 and 61000 on 127.0.0.1. The
second relay simulates a change in client address.

If `tc` fails, check the container engine's kernel for `netem`, `tbf`,
`prio`, `ingress`, `matchall` and `mirred`. Only the remote container
uses `NET_ADMIN` for its own network namespace.

### Native navigation over QUIC

Run from a clean commit on Linux. Reserve the shared Docker fixture for
this sequence. The local control also uses the worktree binary and test
environment prepared here.

```sh
cargo x remote-test --build
cargo x test -- -p yinz-test-support -E 'test(remote_link)' --no-tests fail
cargo x test -- -p yinz-server --test remote_pane_ssh --run-ignored only -j 1 --no-capture -E 'test(link_profiles_ssh::hotel)' --no-tests fail
cargo x test -- -p yinz --bin yinz -j 1 --no-capture --no-tests fail --run-ignored all -E 'test(native_terminal_remote_ssh::sequential_ssh::quic_navigation)'
```

The [probe](../src/unit/navigation.rs) opens a 60 × 16 display-free
native window. The local control connects directly to a debug server
over a Unix socket. Each remote run attaches on Clean to a fresh Debian
release server, verifies one QUIC helper and no SSH forward, then applies
the profile before the first move. It checks transport again at the end
and rejects recovery. As in the typing probe, a missing QUIC helper
before measurement allows up to three fresh setups in total. No measured
run is retried. Connection setup is outside the timing interval.

The window starts on HOME. Cold means the first visit to the other tab
in this attachment, with WEST and EAST tiled side by side. Warm means
returning to either previously seen tab. Each focus move starts with
both prompts visible. The test sends a mapped key (`n`, `l` or `h`) and
immediately sends a different digit for each move, without pumping the
window between them. Before continuing it waits for the destination
echo and compares all three raw input logs with the full expected
histories. After timing ends, the probe types a distinct end marker in
each pane through the same input path. Each recorder logs its marker
before echoing it. The probe waits for all three echoes before comparing
the complete logs again, so a duplicate queued in a hidden pane also
fails the run.

Both clocks start immediately before the navigation key. **Applied**
is client-observed server confirmation, the first applied frame with
the visible cursor at the destination prompt. It can precede the input
acknowledgement. The probe waits for the acknowledgement and echo before
the next move. **Draw** measures readiness for the next local draw.
Neither clock measures server execution alone, GPU submission, compositor
latency or physical presentation.

#### Baseline for #1444

Linux x86-64, clean commit `5c8dcaa4a63bf369103dfbef29ce6ad83713a021`.
Here draw required matching text and a visible destination cursor,
even when both prompts were already visible. Baseline p95s are unavailable.
Each cell gives **draw / applied** in milliseconds, with the median
of the four observations for each repeated action. The single cold
sample per profile and these small medians are descriptive only.

| Link | Cold (1) | Warm (4) | Visible focus (4) |
|---|---:|---:|---:|
| Local | 16.44 / 16.39 | 15.76 / 15.71 | 15.70 / 15.64 |
| Clean | 13.28 / 13.24 | 13.21 / 13.17 | 12.74 / 12.70 |
| Hotel Wi-Fi | 172.19 / 172.12 | 176.44 / 176.40 | 182.72 / 182.69 |
| Synthetic Zeus | 174.87 / 174.84 | 225.62 / 225.56 | 237.70 / 237.67 |

The independent Hotel probe measured 160.46 ms median UDP round trip,
0.49% loss up and 0.43% down, and 10.00 Mbit/s in both directions.
After the guard dropped, UDP and TCP round trips were below 0.1 ms
and the guest had no shaping devices or filters left.

#### Navigation previews for #1455

Linux x86-64, clean probe commit `48f103756b16b655c2fa83eafd1361e01051851c`.
On all three verified QUIC links and the local control, every eligible
move was ready within 1 ms. The first return to HOME still waited for a
server frame. On Hotel Wi-Fi that one fallback took 199 ms and on
synthetic Zeus it took 256 ms.

The same nine moves now sample a draw immediately after the shortcut,
before the digit, then after the digit and on every window turn. No
reader turn separates the two keys. A hit requires the destination
prompt in the copied tab snapshot or a focus outline spanning the
destination tile's center on that immediate draw. Otherwise the clock
continues through the first correct draw, including fallback to live
text and cursor. A freshly captured live frame copied before its ack
counts as live. Typing can dismiss a correct preview before the server
responds. A correction means the preview indicated a different destination
from the confirmed one. The probe rejects wrong destinations and checks
the recorder histories independently.

Each pair below is **median / p95 in milliseconds**. With three or four
samples the nearest-rank p95 is the maximum. The 16 ms goal applies to
eligible draws only and never determines test success. These small samples
describe one run. The change from #1444 measures earlier visual feedback
with a different draw criterion. Server confirmation still depends on
the link.

| Link | Eligible warm draw (3) | Warm applied (same 3) | Visible focus draw (4) | Focus applied (same 4) |
|---|---:|---:|---:|---:|
| Local | 0.150 / 0.391 | 15.934 / 16.481 | 0.112 / 0.134 | 13.874 / 14.271 |
| Clean | 0.508 / 0.514 | 12.984 / 12.992 | 0.406 / 0.411 | 12.831 / 13.456 |
| Hotel Wi-Fi | 0.495 / 0.524 | 177.964 / 199.030 | 0.413 / 0.441 | 171.336 / 192.298 |
| Synthetic Zeus | 0.487 / 0.648 | 244.017 / 268.726 | 0.375 / 0.430 | 226.630 / 396.476 |

For comparison with the full #1444 workload, these warm columns include
**every return**, including misses. Cold columns give single observations.

| Link | All warm draw (4) | All warm applied (4) | Cold draw | Cold applied |
|---|---:|---:|---:|---:|
| Local | 0.271 / 16.093 | 15.655 / 16.481 | 12.130 | 11.545 |
| Clean | 0.511 / 13.782 | 12.919 / 12.992 | 13.240 | 12.642 |
| Hotel Wi-Fi | 0.510 / 199.237 | 188.226 / 199.030 | 175.045 | 174.292 |
| Synthetic Zeus | 0.568 / 256.283 | 249.797 / 268.726 | 206.192 | 205.236 |

* **Eligibility** uses conditions before the key. A warm destination
  must have previously been drawn with confirmed cell measurements at
  this size. HOME initially lacked those measurements. Focus requires
  the visible neighbor and confirmed measurements on the split.
* **Coverage** on each link was 3/4 warm returns, 4/4 focus moves and
  0/1 cold visit. Across links, 28/36 attempts (78%) previewed, with
  12/12 eligible warm hits, 16/16 eligible focus hits and zero corrections.
* **Storage** peaked at 1,228,800 equivalent RGBA bytes per window on
  every link. The virtual surface runs native row preparation, capture,
  retention and presentation selection, storing text in place of textures.
  The estimate sums width × height × 4 per retained tab. Actual GPU
  allocations and physical presentation were unavailable.
* **Fixture** checks measured 168.45 ms median Hotel UDP round trip,
  0.53% loss each way and 10.00 Mbit/s each way.

The separate untimed two-viewer Clean run holds back one reader while
the other viewer writes to a hidden tab and later closes EAST. The first
viewer clicks and reverses focus without processing replies, then tries
to move right against obsolete geometry after the closure. WEST must get
the rejected move's digit. The test also resizes during a preview, warms
the tabs again and interrupts the QUIC helper. The replacement attachment
must start cold. It compares complete logs including end markers and
checks the viewers' final draws against their own applied frames.

#### What the window can preview

Forwarded graphical windows outline an unambiguous neighboring tile or
clicked pane on the next local draw. The outline expires after 750 ms.
The server supplies cursor data only for the focused pane, so the window
leaves the cursor at its confirmed position until focus changes. A known tab
destination can show a retained snapshot until new input or server
reconciliation clears it. Cold or incompatible tabs wait for a live
frame. A snapshot can predate background output. Resize and reattachment
invalidate the cache.

* **Mapped shortcuts.** Native `App::pane_press` uses
  `keyboard::key_message` and `send_input`. The server's
  [client router](../yinz-server/src/client_router.rs) resolves the
  current mode, bindings and input layers. [Routing](../yinz-routing/src/lib.rs)
  sends `SwitchTabNext` or a directional focus instruction to the screen.
  Forwarded graphical windows offer `NAVIGATION` with version 4 pane
  grids. Each snapshot gives the active tab incarnation, current group
  order and only single next-tab, previous-tab and directional focus
  bindings. Use `Navigation::shortcut` on the outgoing key and bytes.
  Raw LF, multi-action bindings, intercepted input and passthrough require
  server resolution. A missing snapshot clears the previous one.
* **Tab-bar clicks.** `App::mouse` sends measured `PaneMouse` when
  pane grids are available, otherwise `Action::MouseEvent`. A bar token
  identifies the bar. The [builtin](../yinz-builtins/src/tab_bar.rs)
  owns the viewer's hit regions, invalidates them on destination changes,
  and translates group positions to global numbers for `SwitchTabTo`.
  Both bundled bars report only inactive tab hits from the frame they
  rendered. The screen checks the layout size, active incarnation, group
  order where applicable and global positions. Use
  `TerminalState::navigation_click` with the displayed frame sequence
  and unmodified press. Discard stale measurements and ambiguous hits.
* **Directional focus.** For a known move between two simple visible
  tiles, geometry gives a candidate for a temporary focus outline.
  [Navigation](../yinz-tab/src/tab/navigation.rs) also checks overlays,
  floating panes, selectability and fullscreen state. Ambiguous neighbors,
  unknown bindings and moves that can cross tabs need server resolution.
* **Pane clicks.** A precise hit gives the visible pane token and grid
  epoch. [Grid state](../yinz-terminal/src/output/native/pane_grid.rs)
  retains tokens by pane while present across reorder and drops absent
  panes. Re-find a token in the new geometry, never by its old index.
  Discard a preview on changed layout, missing token, popup, resize or
  reattachment. A token cannot identify a hidden tab. The
  [mouse handler](../yinz-tab/src/tab/mouse_handler.rs) decides focus,
  selection and click-through. Limit any hint to an unambiguous tile
  interior and leave routing to the server.

For a visible target, match its token with the corresponding
`PaneRect::focused()` in applied geometry. A later frame sequence alone
proves nothing. With negotiated `INPUT_ACKS`, count sent inputs per
connection as [IPC](../yinz-ipc/src/ipc.rs) does. An acknowledgement
covering a mapped key plus matching focus confirms the observed result
for a direct synchronous move. An older acknowledgement leaves it
pending. A covering acknowledgement with different focus should clear
the hint and show server state. It cannot distinguish refusal from a
superseding move. Mouse actions are uncounted and a plugin can act
later. Neither an unrelated repaint nor a subsequent key acknowledgement
proves a click failed. Without a reliable match, expire the hint and
follow the live frame. Never infer success from a timeout.

For tab observations, use `navigation_boundary` after a successful write. Pass the exact input
count for a key only when counting from the beginning of this attachment.
Without acknowledgements there is no key boundary. Pass `None` for a
click. Its first later frame discards the observation without deciding
whether the plugin acted. If the display stays unchanged, expire the
observation locally. A later navigation supersedes the previous one.
Call `supersede_navigation` on other input, resize, or leaving the view.
Check `navigation_progress` only against the active connection. A handled
key can have no effect. Always use the latest applied tab and focus, and
never infer which action caused a change after intervening input.

Keep previews visual only. Send each event once on the original
connection, preserve the existing pending-paste queue for keys, and
never redirect or replay follow-up text into a guessed pane. Mouse
reports use the direct send path. Wire order alone cannot guarantee
completion of an asynchronous plugin switch before typing. The measured
delivery guarantee covers the direct mapped actions only.

### Continuous typing over QUIC

From a clean commit with Docker available, run these commands in order.

```sh
cargo x remote-test --build
cargo x test -- -p yinz --bin yinz --no-tests fail -E 'test(continuous_typing_metrics)'
cargo x test -- -p yinz --bin yinz --no-tests fail --run-ignored only --no-capture -E 'test(/^tests::native_terminal_remote_ssh::sequential_ssh::quic_continuous_typing/)'
```

Each window sends 36 letters at 50 ms intervals to an echoing prompt on
`Rtt150` or `Zeus`. Keys 1–12 measure startup on a new slow connection or transition
after a link change. Keys 13–36 measure steady typing. Before the switch,
both settings send eight extra letters on Clean, waiting for each echo.
With prediction enabled the predictor must have eight quick samples
(≤40 ms) before switching that same window. A busy host can invalidate
this setup. Each setting gets up to three fresh windows to verify QUIC
and complete any warm-up. A missing tunnel or SSH fallback at the prompt
discards that setup. Once measurement starts, transport failures fail the run.

The probe records the first matching prefix in the next draw and the
applied frame after each key and each window turn. A preview must precede
confirmation, even when a batch accounts for several letters. Misses are
grouped by the predictor state at keypress. The probe checks QUIC, exact
remote input and matching final screens. Latency and preview rates are
observations only.

One Linux Docker run at `ae3503713482dc976fae0d88694de2c5db042d26`
gave the following median / nearest-rank p95 delays in milliseconds.
Loss is random and each row covers a small sample.

| Start | Prediction | Phase | First draw | Confirmed | Previewed | Longest miss | Miss reason |
|---|---|---|---:|---:|---:|---:|---|
| Rtt150 | on | startup | 0.13 / 153.83 | 153.91 / 304.41 | 11/12 | 1 | unproven |
| Rtt150 | on | steady | 0.12 / 0.16 | 153.85 / 254.35 | 24/24 | 0 | — |
| Rtt150 | off | startup | 182.39 / 325.59 | 182.39 / 325.59 | 0/12 | 12 | inactive |
| Rtt150 | off | steady | 153.64 / 153.99 | 153.64 / 153.99 | 0/24 | 24 | inactive |
| Clean → Rtt150 | on | transition | 153.83 / 154.27 | 153.84 / 154.27 | 5/12 | 7 | fast-link |
| Clean → Rtt150 | on | steady | 0.12 / 0.16 | 154.16 / 285.48 | 24/24 | 0 | — |
| Clean → Rtt150 | off | transition | 177.25 / 321.58 | 177.25 / 321.58 | 0/12 | 12 | inactive |
| Clean → Rtt150 | off | steady | 154.10 / 284.51 | 154.10 / 284.51 | 0/24 | 24 | inactive |
| Zeus | on | startup | 0.16 / 205.25 | 214.89 / 413.62 | 11/12 | 1 | unproven |
| Zeus | on | steady | 0.12 / 0.16 | 325.80 / 623.97 | 24/24 | 0 | — |
| Zeus | off | startup | 243.67 / 761.74 | 243.67 / 761.74 | 0/12 | 12 | inactive |
| Zeus | off | steady | 313.26 / 561.68 | 313.26 / 561.68 | 0/24 | 24 | inactive |
| Clean → Zeus | on | transition | 218.79 / 449.72 | 319.69 / 449.72 | 4/12 | 8 | fast-link |
| Clean → Zeus | on | steady | 0.14 / 0.21 | 237.19 / 388.02 | 24/24 | 0 | — |
| Clean → Zeus | off | transition | 221.42 / 370.29 | 221.42 / 370.29 | 0/12 | 12 | inactive |
| Clean → Zeus | off | steady | 371.90 / 646.83 | 371.90 / 646.83 | 0/24 | 24 | inactive |

On startup the predictor waits for proof of echo. Several queued keys can
then appear together before their own confirmations. After switching from
Clean, the speed estimator still classified the link as fast for seven
consecutive misses on Rtt150 and eight on Zeus. Its rolling window retains
quick samples until enough slow echoes arrive.

With prediction enabled, all 24 steady keys in each run appeared before
confirmation. Even on Zeus, steady first draw stayed below 1 ms at p95
while confirmation reached 624 ms at p95. Without prediction, median
steady first draw on Zeus exceeded 300 ms in both scenarios.

This simple prompt reproduced transient delay with prediction enabled.
The sustained lag reported in #1413 remained unobserved. Try a Codex or
Claude composer on Zeus to check workload effects. This display-free
probe measures what the window would draw. If both measures are prompt
during reported lag, measure presentation in a real window.

#### Sustained typing follow-up (#1416)

At `77a064d4df36dca6f3ec71b25ec5d01c87c4b179` the Linux Docker probe
again previewed 24/24 steady keys with a longest miss of zero for both
starts. With prediction off each missed 24 in a row. The enabled runs
missed one unproven startup key and seven fast-link transition keys.
Remote input was exact and the final screens agreed.

The first draw alone cannot detect a preview that disappears on a later
frame. The test `continuous_typing_survives_partial_echoes_and_unrelated_frames`
replays captured Codex and Claude output at the same typing cadence.
With three keys still pending after each partial batch, the drawn line
stayed intact through each echo and through frames with an unchanged
cursor row. The last echo removed the overlay before the handled count
advanced. The 250 ms quiet period delays that count. Render acknowledgments
pace frames separately.

Neither check reproduced an independent reconciliation gap. The window
still suppresses the overlay while the cursor is hidden or displaced,
and the predictor requires an unambiguous match. The replay exercises
visible cursors and a single line, so it cannot rule out gaps during
live composer redraws or wrapping.

#### Matched comparison after adaptation and media pacing (#1413)

After a sudden slowdown, previews resumed two keys earlier on Rtt150
and three earlier on synthetic Zeus than in the #1419 run above. Steady
coverage was already complete. A new Zeus connection still spent up to
414 ms waiting for evidence that the prompt echoes input.

These Linux Docker measurements used the same 36-key probe and a fresh
`cargo x remote-test --build` at clean commit
`a530719d2d185f8e07b755e75a5f4c17e31b3580`. Run the shared fixture
serially. Times are median / nearest-rank p95 in ms. Appearance measures
the next draw's contents and confirmation measures the applied remote
frame. Neither measures when pixels reach the display.

| QUIC link | Prediction | Phase | Appearance | Confirmation | Previews | Longest miss | Miss reason |
| --- | --- | --- | ---: | ---: | ---: | ---: | --- |
| Rtt150 | on | startup | 0.14 / 154.18 | 153.88 / 154.53 | 11/12 | 1 | unproven |
| Rtt150 | on | steady | 0.12 / 0.16 | 153.91 / 154.53 | 24/24 | 0 | — |
| Rtt150 | off | startup | 154.25 / 321.83 | 154.25 / 321.83 | 0/12 | 12 | inactive |
| Rtt150 | off | steady | 154.88 / 284.12 | 154.88 / 284.12 | 0/24 | 24 | inactive |
| Clean → Rtt150 | on | transition | 78.35 / 153.76 | 153.73 / 321.42 | 7/12 | 5 | fast-link |
| Clean → Rtt150 | on | steady | 0.10 / 0.14 | 153.54 / 233.96 | 24/24 | 0 | — |
| Clean → Rtt150 | off | transition | 164.58 / 324.36 | 164.58 / 324.36 | 0/12 | 12 | inactive |
| Clean → Rtt150 | off | steady | 154.28 / 265.12 | 154.28 / 265.12 | 0/24 | 24 | inactive |
| Zeus | on | startup | 138.67 / 413.82 | 259.84 / 413.82 | 7/12 | 5 | unproven |
| Zeus | on | steady | 0.12 / 0.14 | 271.70 / 490.28 | 24/24 | 0 | — |
| Zeus | off | startup | 218.50 / 262.23 | 218.50 / 262.23 | 0/12 | 12 | inactive |
| Zeus | off | steady | 343.39 / 552.28 | 343.39 / 552.28 | 0/24 | 24 | inactive |
| Clean → Zeus | on | transition | 160.79 / 235.69 | 219.53 / 260.76 | 7/12 | 5 | fast-link |
| Clean → Zeus | on | steady | 0.12 / 0.16 | 238.56 / 422.36 | 24/24 | 0 | — |
| Clean → Zeus | off | transition | 233.36 / 260.98 | 233.36 / 260.98 | 0/12 | 12 | inactive |
| Clean → Zeus | off | steady | 251.98 / 354.13 | 251.98 / 354.13 | 0/24 | 24 | inactive |

Both enabled Zeus steady samples met all four exploratory goals.
Coverage exceeded 95% and was complete, so appearance p95 also measures
preview p95 (under 32 ms). Confirmed medians were under 300 ms and p95s
under 600 ms. The direct start previously missed both confirmation goals.
After Clean, confirmation p95 rose from 388 to 422 ms. Random loss and
24 keys per sample limit comparisons. At startup, unproven misses rose
from one to five on Zeus. With partial coverage the appearance column
includes waits for confirmation.

The #1414 Clean → Rtt150 rerun at `5e07de463` also missed seven keys
before reaching 24/24 steady previews. With eight samples in hand, #1415
lets five consecutive echo delays over 60 and at most 250 ms override
older quick samples. A longer stall breaks the streak.

The deterministic Clean → Rtt150 replay tests the same predictor at
50 ms per key with two echo schedules. When the first three echoes arrive
together and the rest arrive individually, the first preview appears
after nine presses (450 ms). When every echo arrives individually, it
appears after seven presses (350 ms). The overlapping-input replay above
gave no reason to change reconciliation or relax prompt privacy.

#### Applied echo under load

The independent [compression benchmark](render-profiling.md#independent-native-frame-compression)
(#1417) found that Zstandard level 1 saved 32.72% on typing at 2.58 µs
combined codec cost per frame. That saves an estimated 0.60 ms at
512 kbit/s. A repaint saved 98.55% at 24.84 µs, about 929 ms on that
link. Noise grew and level 3 saved only 32 extra bytes across 33 keys.
#1418 therefore negotiates level 1 on QUIC, trying frames from 117 bytes
and requiring 16 bytes net savings. SSH stays raw.

Even with compression, #1420 measured a 262,471-byte initial image
frame against a 32,768-byte QUIC window. Its ACK took 4,502 ms. The
sender checks the budget before building a frame, so shrinking the
general four-frame window would still allow that first overshoot.
Portable media now starts at 64 KiB and uses a 200 ms allowance when a
late ACK shows that even 500 ms of traffic would carry less than 64 KiB.

Each cell below follows **before pacing → initial pacing → post-repair**.
The first two runs from #1420 predate the repeated-redraw and test writer
repairs. The last used the commit above. All used Docker Rtt150 with
negotiated compressed QUIC without fallback or a separate SSH run.
Times are applied-frame median / p95 in ms for 40 keys and five Ctrl-C
interrupts per 24-row flood, or 12 keys and **one** interrupt per 2 MiB
image. Single times measure one event.

| Transport and load | Key to echo | Ctrl-C to prompt | Command to first chunk and prompt |
| --- | --- | --- | --- |
| QUIC flood | 168/314 → 168/312 → 170/336 | 200/205 → 221/332 → 178/192 | — |
| SSH flood | 220/347 → 228/379 → 226/451 | 221/336 → 245/394 → 205/301 | — |
| QUIC image | 506/689 → 497/558 → 484/658 | 518 → 443 → 486 | 5277 → 1231 → 1235 |
| SSH image | 546/1097 → 498/537 → 498/540 | 555 → 410 → 523 | 4446 → 1223 → 1222 |

Both flood interrupt p95s met the separate 1 s goal, even before pacing.
Five samples make p95 the maximum. Flood echo tails varied and image
echoes still took roughly half a second. The clearest gain was reaching
the first chunk and prompt several seconds sooner on both transports.

#### Correctness and limits

The typing probes verified exact remote input and final screen agreement.
Hidden prompts stayed private over QUIC and SSH. Focused tests also
checked that fast links draw nothing early, reconnect clears pending
previews and simulated sleep requires fresh contact. Physical sleep
remains a manual check. Forwarded SSH recovered across repeated cuts.
After a 75 s cut and address change, QUIC showed the current screen and
all input 2.64 s after restoration. Beyond the ten-minute relay limit,
the recovery test requires a new tunnel to the same session, a current
screen and exact input before and after the outage. Input stranded on
the expired stream must stay discarded.

The original Zeus report measured ping alone. The synthetic profile
can reproduce a burst waiting for proof or slowdown detection. It cannot
identify the original transport, live application redraws or presentation
delay on that Tailscale path.

### Sleep and wake

Check sleep and network changes on a real client. Compare SSH recovery
with QUIC sleeps shorter and longer than 10 minutes. Verify that the
same process resumes, the screen repaints and input arrives once.
Automated macOS loopback checks exercise the relay, helper and SSH fallback
with stubs. They do not exercise real sleep, Tailscale or address changes.

### Native inventory

Build the SSH fixture from the current clean commit. Leave UDP port
2223 free on IPv4 loopback. These tests take the fixture lease directly,
so select them with nextest. Only the signal case needs a desktop.

```sh
cargo x remote-test --build
cargo x test -- -p yinz --bin yinz --run-ignored only -j 1 -E 'test(=tests::native_terminal_remote_ssh::inventory_ssh::window_polls_inventory_over_ssh)' --no-tests fail
cargo x test -- -p yinz --bin yinz --run-ignored only -j 1 -E 'test(=tests::native_terminal_remote_ssh::inventory_ssh::graphical_cli_reaps_inventory_ssh_on_signal)' --no-tests fail
```
