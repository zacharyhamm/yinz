# Native web listener

The web listener is disabled by default. It provides native password login, bearer
sessions, logout/revocation, HTTP health checks, frozen public pages/assets and
local `yinz web status` diagnostics. Authenticated application routes dispatch to
the configured web plugin. By default that is the builtin `web` plugin, which
serves the mobile agent app described in [the builtin mobile app](#builtin-mobile-app).
Native auth endpoints and rejected requests never dispatch to the plugin.

## Local startup and smoke test

From this checkout, install both its binary and builtin files into private
scratch directories. `--data-dir` installs the builtin plugin files, including
the web app's frontend under `plugins/builtins/web/static/`, before the
binary. The app's server side is part of the binary. Do not copy a binary from another worktree or share `target/`.
The development profile avoids a release build for this local check:

```sh
umask 077
mkdir -p target/web-smoke /tmp/yinz-web-smoke-data /tmp/yinz-web-smoke-config
cargo x install target/web-smoke/yinz --profile dev --data-dir /tmp/yinz-web-smoke-data
./target/web-smoke/yinz --data-dir /tmp/yinz-web-smoke-data set-password
```

Enter and confirm a password of at least 12 Unicode characters. Input is hidden;
Ctrl-C cancels and restores the terminal. For automation use `--password-stdin`
with one UTF-8 line from a secret provider; do not put passwords in command
arguments. Input is limited to 1024 bytes, rejects NUL, and strips a final LF or
CRLF. Clear and revoke modes do not prompt or read stdin. The success message
suggests status for the same data directory; include `--config-dir` as below once
you create the smoke configuration. Recovery suggestions from status retain both
the selected data directory and explicit configuration options.

Write `/tmp/yinz-web-smoke-config/config.kdl`:

```kdl
web {
    enabled true
    address "127.0.0.1"
    port 7419
}
```

Start a fresh session in a terminal:

```sh
./target/web-smoke/yinz --data-dir /tmp/yinz-web-smoke-data --config-dir /tmp/yinz-web-smoke-config --session web-smoke
```

In another terminal:

```sh
curl -i http://127.0.0.1:7419/healthz
curl -i http://127.0.0.1:7419/
```

Health returns `200` JSON containing `"ok":true`; a direct loopback probe also
includes the current session name. Once the builtin app has published its pages,
`/` returns the app shell and `/login` the sign-in form. Readiness requires both
successful completion of the configured plugin's load hook (including deferred
work) and a nonempty publication from its selected live parent generation. Partial
publications are hidden. Until ready, public GET and HEAD return a generic `503`;
loading/retrying pages include `Retry-After` and an HTML refresh so an already-open
browser/PWA can recover without signing in. Terminal failure and permission-blocked
pages say **Yinz web is unavailable** and do not refresh endlessly. Internal errors
and paths never appear in these pages. The terminal session remains usable.
Frozen ready pages/assets support `HEAD`, strong ETags and conditional `304`.
Open `http://127.0.0.1:7419/` in a desktop browser to sign in with the password.

Set these in `config.kdl`, or with **Configuration…** and then **Web access** in the command
palette. Every setting in `web { ... }` takes effect at the **next session start**, including
enabled/disabled, port, plugin and host/origin/identity allowlists. Reloading config
in a live session does not replace its listener or plugin parameters. Only `yinz web status` reads
`https_port_hint`, each time you run it. The palette refuses a **Listen address** that other
computers can reach until **Network access** is on, and an allowed address without a scheme and
host. Password changes are live:

```sh
./target/web-smoke/yinz --data-dir /tmp/yinz-web-smoke-data set-password --revoke-sessions
./target/web-smoke/yinz --data-dir /tmp/yinz-web-smoke-data set-password --clear
```

Revocation retains the password hash and rotates its verifier ID. Setting a new
password rotates the salt, hash and ID. Both actions invalidate `sessions.json`;
every device is revoked across live servers and replacement sessions. Clearing
removes password and sessions files,
closes admission and releases enabled listeners within about one second. A new
valid password lets a waiting enabled session bind without restarting. All modes
operate on the local data directory, even if `--remote` was supplied. To provision
a remote machine, run this local command on that machine explicitly.

## Listener ownership and recovery

A secure password is required **before binding**, even for `/healthz`. Missing,
malformed, oversized, insecure or unsupported password files leave the listener
unbound. Use `set-password` to replace an invalid file; do not hand-edit a PHC
string or relax its permissions. The `web/` directory is private, updates lock a
persistent `.lock`, and password files are atomically published at mode 0600.
Never remove `.lock` while any process uses the directory. Clear never follows a
password/session symlink.

Each bound session writes its own private
`web/listeners/<pid>-<random-number>.json`, version 1, containing PID, unique
instance ID, effective socket address, current session name and optional immutable
startup configuration and optional application readiness (records are limited to
64 KiB). The readiness snapshot includes phase, target/load/generation, attempts,
retry eligibility and finite sanitized failure/ownership categories. It is updated
on transitions, without writing a changing countdown. Port 0 is supported
for tests: read the effective address from this record. The record follows session
rename and is removed after its listening socket closes. `yinz web status` probes
local `/healthz` to identify the responding session and binding instance. Only a
matching instance and session establish effective startup policy; reusable session
names alone cannot verify crash leftovers or legacy health responses. Direct
loopback GETs without forwarded or Tailscale headers include the public instance
identifier, which stays stable across rename and changes on a new binding. Status
distinguishes startup policy from current disk configuration. Legacy records
report unknown policy; records without application fields report readiness unknown.
Failed probes never prove staleness: cleanup requires a dead PID and a locked
identity recheck. Unsafe, malformed, replaced and ambiguous records are preserved.
Cleanup failures are logged
and do not hold the port. Failure to safely publish a record releases the listener
and retries; it never reports the listener as serving.

The configured publisher is reserved before initialization, including headless
restoration during live update. A bound listener's regular poll drives recovery;
public navigation does not dispatch application API requests. After an initial
initialization/publication failure, the host permits at most three automatic
retries, delayed 1, 5 and 30 seconds after each preceding failure. A load that
never publishes has a 60-second active readiness deadline. Waiting for a permission
decision for the selected publisher blocks recovery without cancelling its prompt;
explicit denial for that publisher and invalid plugin declarations are terminal.
A permission prompt or denial belonging only to another client’s nonselected
plugin instance leaves the working web app available. Update pause freezes
deadline, backoff and stability clocks. Stop/shutdown suppress further starts.

Brief success does not replenish the retry budget: the app must stay ready for 60
active seconds. Explicit configured-plugin reload/restart resets it immediately.
Exhaustion requires local correction and reload; a permanently broken installation
is not promised eventual recovery. Existing browser sign-ins and push subscriptions
remain native state and survive guest recovery. After correcting missing builtin
files, permissions or plugin code, the existing workaround is:

```sh
yinz --data-dir PATH --config CONFIG --session SESSION plugins reload web
# Or retain --config-dir DIR when that selects your configuration.
```

Use the effective configured plugin instead of `web` for a custom app. Keep your
original data/config selectors so the command reaches the intended installation.
An intentionally stopped app stays stopped: stop removes its loaded identity, so
use `plugins start` rather than `plugins reload` to bring it back:

```sh
yinz --data-dir PATH --config CONFIG --session SESSION plugins start web
```

Retain `--config-dir DIR` if you used it, and substitute the effective configured
alias/location for a custom app. Status provides `start` guidance for a verified
stopped app and `reload` guidance for a retained failed app, beside that listener's
session. Replace its SESSION/PLUGIN placeholders before running the command.
Legacy or unverified records do not supply a recovery action.

Changing the startup-only `web` block requires a new session, not just a plugin
reload.

An occupied port leaves an eligible session waiting. It retries after three
seconds plus up to one second of jitter; other bind/publication errors back off
longer. When the holder exits or quiesces for an update, it first releases the
socket, then drains admitted connections in the background for at most two
seconds. Another eligible session can take over. Old keep-alive connections cannot
resume admission after password loss, quiesce or shutdown. This offers no defense
against another local user binding the port first; use a trusted single-user host
and verify the process behind the port when configuring a proxy.

## HTTP policy and optional tailnet access

Bind to loopback unless non-loopback exposure was explicitly configured. Requests
must have a single valid allowed Host: loopback, a `.ts.net` name, or an exact
`allowed_hosts` entry. POSTs require an exact permitted Origin (including port),
JSON content type and acceptable fetch metadata, including on health/static/login
paths. Forwarded host/identity fields are trusted only from a loopback transport
peer; they never bypass Host validation. `tailscale_users` is an additional identity
restriction, not a replacement for authentication. A direct loopback GET health
probe without forwarded/Tailscale headers bypasses only this identity restriction
so local status can identify the listener; Host and Funnel checks still apply.
Funnel-marked requests are
rejected. No CORS or HSTS headers are added.

For optional tailnet-only access, configure Tailscale Serve to forward HTTPS on a
chosen port (for example 7443) to `http://127.0.0.1:7419`. Consult the installed
`tailscale serve --help` for its current command syntax. Do not enable Funnel.
Before relying on this deployment, verify Serve's actual Host, Origin,
`X-Forwarded-Host`, `X-Forwarded-For`, `Tailscale-User-Login` and Funnel-marker
behavior against this native policy. Live proxy/phone verification has not been
performed: the builtin app was exercised only by desktop-browser emulation
(see [testing the builtin app](#testing-the-builtin-app)).

Yinz-created responses receive CSP, nosniff, no-referrer, DENY, COOP, CORP and
Permissions-Policy headers. Native/API responses use no-store; frozen files use
no-cache. API responses vary on Authorization. Hyper itself may generate empty,
connection-closing `400`/`414`/`431` parser rejections before the service runs;
those transport responses may lack the Yinz headers and never dispatch or serve
content. Idle/header deadlines close the connection; bodies have a ten-second
deadline, size limits, strict UTF-8 and connection-close handling on partial reads.

## Bearer sessions and native endpoints

All endpoints use JSON and `Cache-Control: no-store`. POSTs must pass the same
Origin, fetch metadata and JSON content-type policy as other routes. Login bodies
are limited to 4096 UTF-8 bytes:

```json
{"password":"from your secret provider","label":"My phone","remember":false}
```

`POST /api/login` returns `200 {"token":"yzw1_...","session":{...}}`. Keep the
returned token secret and send exactly one `Authorization: Bearer TOKEN` header.
Cookies and query parameters do not authenticate. `GET /api/session` returns the
public session ID, label, creation, last-seen, absolute and idle expiry timestamps
in Unix milliseconds. `POST /api/logout` and `POST /api/logout-all` take `{}` and
return an empty `204`; logout-all rotates the verifier ID and revokes every device.
Wrong native methods return `405` with `Allow`.

Login rejects malformed JSON, unknown/duplicate fields, wrong types, NUL and
passwords over 1024 UTF-8 bytes with `400 invalid_request`. Labels are at most
128 bytes, with whitespace collapsed and remaining controls rejected; absent or
blank labels use a sanitized, capped User-Agent or `Browser`. Wrong passwords
return `401 invalid_credentials`. Missing/malformed/revoked bearer tokens return
`401 unauthenticated` and `WWW-Authenticate: Bearer`. A missing/invalid password
returns `503 no_password`. Unsafe, corrupt or unsupported session stores fail
closed with `503 session_store_unavailable` and are not overwritten by login.
Recover with `set-password --revoke-sessions`, setting a new password, or clearing.
Login returns `503 session_store_busy` when another task or process keeps the store
locked for two seconds. Nothing is wrong with the store: send the login again.
Policy, body and transport failures keep their `400/403/408/413/415` codes.

Random 256-bit tokens are never stored: `web/sessions.json` holds SHA-256 hashes
and independent public IDs. It is owned, private (0600), nonsymlink, at most
256 KiB and atomically updated under the persistent password lock. At most sixteen
sessions survive; login evicts the oldest last-seen session with a stable ID tie
break. Absolute expiry uses `session_days` (default 30). Idle expiry is twelve
hours without remember and fourteen days with remember, capped by absolute expiry.
Equality at either deadline expires the session. Authentication persists the
last-seen timestamp under the same lock used by session mutations and push expiry
checks before accepting activity. Independent processes therefore see renewed idle
deadlines when checking or pruning push subscriptions. A touch rewrites the session
snapshot only when it is at least sixty seconds past the persisted timestamp, so the
persisted value, and the idle deadline derived from it, lag the latest activity by
less than a minute. Write failures reject authentication. Touches cannot restore
externally revoked rows.
Password rotation/revocation works across independent server caches and takeover.

Argon2id runs off the async executor: one active verification and two waiters;
queue overflow returns `429` with positive `Retry-After`. Five completed wrong
passwords per client in fifteen minutes cause a sixty-second lockout, doubling
on repeated lockouts up to fifteen minutes. Success resets that client's history;
escalation expires after fifteen minutes without failure. Thirty global failures
per hour lock new logins for fifteen minutes, deliberately trading login
availability for brute-force resistance. Existing sessions remain usable. Client
keys use a single bounded Serve identity only from loopback, otherwise peer IP;
X-Forwarded-For is not trusted for limiter identity. Missing identity (including
Funnel/tagged clients) shares the proxy's peer bucket. Local processes are trusted
when using a local proxy. Client history is bounded to 1024 keys plus a conservative
overflow bucket. API sessions get 60 requests/second, burst 120; public `/`, `/login`
and `/static/**` share 50/second, burst 100, including HEAD/304/starting replies.
Health is excluded. Every limiter denial returns `429` and positive `Retry-After`.
Passwords, bearer tokens/hashes, Authorization and native auth bodies never enter
plugin requests or logs. Plugins receive only the public session ID and label.

### Terminal socket

`GET /api/agent/term/socket` upgrades to a WebSocket that streams one live agent's
terminal frames and carries its input. It replaces terminal polling when the active
web plugin allows it, and the polling routes remain the fallback.

Browsers cannot attach headers to a WebSocket, so the upgrade carries no
credentials. It must pass the same Origin and fetch-metadata checks as a POST, or
it gets `403`. A request without valid version 13 upgrade headers gets `426`.
The first text message must arrive within five seconds, or half the connection's
idle timeout if that is shorter. A late first message closes the socket with `1013`:

```json
{"token":"yzw1_...","agent":{"id":"...","kind":"codex","session_id":"..."},"after":"3:1024"}
```

The token is authenticated once, and charged once against the session's API
budget; an exhausted budget closes the socket with `1013`. The listener then dispatches the plugin route
`POST /api/agent/term/stream` as that session, with body `{agent, after}`.
The plugin admits the stream by answering it like `terminal`. A plugin that does
not register the route refuses every stream, and the client polls instead.
Streamed output reaches the browser without the plugin's `POST /api/agent/term`
route, so admitting the stream must say that route would serve the same reads.
The SDK admits it only while its own read route serves them. A plugin that
replaces or removes that route gets `403 stream_refused` from the SDK's stream
route, and the client polls through the plugin's route, until the plugin
registers a stream route of its own.

Admitting the stream admits its output. The socket also carries input only when
the answer adds `"input": true`. Streamed input reaches the owning screen without
the plugin's `POST /api/agent/term/input` route, so that grant must say the route
would accept the same writes. The SDK grants it only while its own input route
serves those writes. A plugin that replaces or removes that route still streams
output, and the client sends input through the plugin's route. Any other `input`
value, or none, refuses streamed input.

Server messages are JSON text:

- `{"type":"frame","terminal":{...}}` carries a terminal frame, in the same shape
  as the polling response. The first frame is the plugin's answer, and only it adds
  `"input"`: true when the socket takes input, false otherwise. Later frames
  arrive as the pane produces output. After the first frame, a snapshot, or a
  snapshot's last part, the next read follows at once even when it is empty, so the
  client can release input. A resumed client may be mid-snapshot, so the socket
  settles its first frame too. Otherwise an idle stream sends nothing but pings.
- `{"type":"error","source":"read","outcome":"...","message":"..."}` reports a
  failed read, and `"source":"input"` a failed write, just before the socket closes.

On a socket that takes input, the client sends `{"type":"input","data":...}`,
where `data` is the `data` value of a terminal input request. Input on a socket
without the grant is refused with `4403`. Input is written in order, one request at a time.
A failed write reports an error, closes the socket and drops later input. Each
socket accepts 100 input messages per second, burst 200, and at most 64 queued
messages. A message the socket refuses, because it is
malformed, over either limit, or sent during a live update, is reported as a
failed write before the close. Messages are at most 64 KiB; a larger one drops
the connection without a report or a close frame. Input already queued when a
socket closes is still written, unless its session has ended or a live update
has begun. So is input that crosses a `1001` close on the wire: the client
resumes without sending it again, so the socket keeps taking input for up to a
second after that close, until the client's own close arrives.

Each read and write still passes the owning screen's agent guard. Every five
seconds the socket checks that its session is still valid, without touching it,
and that no live update has quiesced the session. A logout therefore closes the
socket within five seconds. A session store that cannot be read closes it with
`1013`, not `4401`. The server pings at half the idle timeout. Those pings keep
the connection's idle timer fresh, so a peer that sends nothing back, not even a
pong, for six ping periods is dropped without a close frame. So is a peer that
stops reading: one that has not taken a message within the same six ping
periods. Each web
session may hold four sockets, with sixteen in total. A socket also holds its
connection's place under the connection limit and its five-minute lifetime.

| Close code | Meaning | Client action |
|---|---|---|
| 1000 | The client closed the socket | None |
| 1001 | Connection lifetime or listener shutdown | Reconnect with the last cursor |
| 1013 | Updating, unavailable, rate limited, a late first message, or the terminal is mid-escape | Retry shortly |
| 4400 | Malformed message | Fall back to polling |
| 4401 | Unauthenticated, or the session ended | Sign in again |
| 4403 | The plugin refused the stream, or input it did not grant | Fall back to polling |
| 4409 | The agent's target changed | Treat the target as gone |
| 4429 | Too many sockets, or input over its rate | Fall back to polling |
| 4500 | The terminal failed | Reconnect or poll |

## Builtin mobile app

The default web plugin is the builtin `web` plugin (`yinz:web`, through the
default `web` alias with `shared true`). Only the session that serves
`web { enabled true }` loads it, headless. Builtins already hold `RunCommands`,
so it publishes without a permission prompt. It is a Rust SDK plugin inside the
Yinz executable. The server runs its own verified image as the plugin process,
so a live update or rollback keeps the app and the server on the same version.
Its `load` subscribes to the agent-view replies, freezes `builtin:web/static`
under `/static/` and publishes `/` and `/login`. If a step fails, the load fails
and the server retries it within the startup budget above. Only the static files
are installed separately. A `web.scm` left in `plugins/builtins/` by an older
installation is ignored.

Replace the plugin with `web { plugin "…" }` to customize the app. The builtin
has no render hooks. For a custom site, use a v1 manifest with RunCommands and publish the pages and assets from your own runner. See the [Rust examples](PLUGINS.md#rust-manifest-examples).

The only plugin configuration the app reads is `title`: 1–64 characters, not
blank and without control characters. Anything else keeps the default `yinz`.
The alias in your configuration replaces the default alias, so keep
`shared true`:

```kdl
plugins {
    web location="yinz:web" {
        shared true
        title "Agents"
    }
}
```

Each page embeds a public bootstrap object with the title, poll intervals
(list 3 s, timeline 2 s, terminal 250 ms when polling, usage 60 s), the list's quick keys and
request timeouts (10 s for reads, 45 s for actions). It never contains other
plugin configuration or secrets.

### What the app offers

- **Agents** (`#/`) shows live agents from the serving session and its cached peer
  sessions, grouped by their pane's Yinz tab group. Each heading shows the group
  name, agent count, and owning session, including when only one group has
  agents. The header and the group heading stay pinned at the top while the
  cards scroll beneath them. If headings in one session share a group name, each matching group
  also shows its stable group ID. If distinct session names differ only in
  whitespace, their headings preserve the original spelling and show an
  ordinal such as **1 of 2**. Sections appear in the order their first
  agent appears in the list returned by the hooks. By default, cards within
  a group follow pane ID order. Replies and state changes update them in place.
  At 720 CSS pixels and wider, new agents join at the end while the mouse
  moves over the list. Cards return to the server's order when the pointer
  leaves or has been still for 30 seconds. A card without usable group
  information appears under **Tab group unavailable** for its session.
  If the owning session is also missing, the heading says **Owning session unknown**.
  Stored membership still applies when `tab_groups` is off in the terminal.
  Local moves and renames appear on the next successful list update, and peer
  changes appear after the serving session's peer cache refreshes. For peers,
  headings and session badges use the scanned socket name, even while the cached
  checkpoint still contains an older name. Each card
  shows its state and any custom status text. The header's attention count
  includes all waiting agents in the snapshot, even when a hook hides some
  cards. Selecting the count focuses and reveals the next waiting card with
  an Open link in displayed order, wrapping back to the first. When multiple
  waiting cards are reachable, press Tab from a card's main Open link to reach
  its **Next waiting agent** button. Enter on the focused Open link opens the card.
  At 720 CSS pixels and wider, the count also opens that agent, starting after
  the one on screen. A card's **Next waiting agent** (**Next ›** at 1100 CSS
  pixels and wider) opens the one after that card. Both leave focus on the opened
  agent's card, so repeating either reaches every waiting agent in turn.
  Waiting agents show an approximate age such as **5m**, the time since the agent
  last reported. Above the group, **Needs you in other groups** lists the waiting
  agents the current group does not show. When you open a group, the longest waits
  come first. Ages update in place and new waits join at the end. The list shows
  four agents (three on phones), then **Show more**. Select one to open it.
  The list omits agents without live controls. Quick keys that an update has
  just moved or added ignore presses for
  0.4 seconds and say so, so that a tap aimed at one agent does not answer another.
  A double-click on a quick key sends it once.
  A card says **Not sent** when a message to its agent failed, **Check message** when its
  outcome is not known, so it may have arrived, and **Draft** when you left unsent text
  with an agent that is not open. The rows of **Needs you in other groups** say so too.
  The marks survive a reload in the same tab. **Draft** clears once you send or delete the text, and the other two once you
  send, discard or dismiss the message on the agent's page.
  Task titles use the theme's accent color, or a bright neutral at 1100 CSS pixels
  and wider, where solid accent marks only primary commands. Replies use the
  main text color. Each card previews the main conversation that its Timeline
  opens, excluding worker replies. Default reply previews retain up to 160 Unicode
  characters, with an ellipsis for locally or upstream truncated text, and display
  at most three lines. Blank replies take no space. Open the agent's timeline and
  message reader for longer content. Badges mark peer sessions, the
  desktop-focused agent, SSH hosts and Bubblewrap checkout roots. Waiting cards
  have quick keys and an **Open** button. Below 1100 CSS pixels the Agents
  header has icons for **Switch group**, whose list marks groups with waiting
  agents, and **Refresh**. Open **Menu** for
  **Log out** and **Log out everywhere**, which asks for confirmation.
- When a tracked Codex or Claude Code pane asks a multiple-choice question,
  open **Timeline**, select the answers, and choose **Submit answers**. The form
  lists what is **Still to answer**. In the form, Enter ticks or clears a checkbox and
  submits from a text answer. Shift+Enter never submits. The terminal
  picker stays available. Answering in either place closes the form on the next
  refresh. If Yinz temporarily loses contact with the question owner, the form
  keeps your selections and text in memory. You can submit again once the owner
  confirms the same question is open. Unsent answers also stay in memory while you
  use another tab or agent, until you reload the page. A replacement question
  starts blank. If an answer or decision cannot be sent, the form says why, or a
  message does when the form is out of view or has closed.
  Claude supports multiple selections when the question offers them.
  Live answers require a local supervised pane on the web server’s machine,
  including Bubblewrap panes and panes in peer sessions. Claude must publish its interactive picker
  status, as it does in Claude Code 2.1.334. For Claude started outside the Yinz agent
  launcher, refresh the hook with `yinz hooks install --agent claude` and restart Claude.
- When Claude asks for a tool permission, Timeline shows the tool and its arguments
  with **Allow once** and **Deny**. When Claude asks to exit plan mode, Timeline shows
  the proposed plan with **Approve plan in Manual mode** and **Keep planning**.
  The terminal picker stays available. These controls use the same local pane
  and hook setup described above. For the first 0.4 seconds after a request appears,
  or **Latest** or **Needs your answer** brings it into view, its buttons ignore clicks
  and taps and say so, so that a click aimed at something else does not answer it. The
  keyboard works at once. **Submit answers** does the same, also when a form with kept
  answers comes back.
- A permission for a shell command shows the command
  above the complete arguments. If a permission, plan or question is scrolled out
  of view, Timeline shows a **Needs your answer** button that reveals it. While one
  is open, **Term** names it in a bar with **Answer in Timeline**. Neither button
  sends anything to the agent.
- On phones, once you answer a waiting agent or it stops waiting, a bar above the
  prompt box says how many more agents need you. Its **Next** opens the next one in
  the same history entry, so **Back** returns to the list.
- At 720 CSS pixels and wider, the current group stays on the left while
  **Timeline** and **Term** (and, at 1100 CSS pixels and wider, **Split**) open
  on the right. **Inspector**, the panel icon at
  the right end of the detail title row, opens the Right Inspector and moves
  focus to it. Its **Info** tab holds the agent
  information, usage, run details and lineage. Its **Reader**, **Keys** and
  **Prompts** tabs replace the reader, Send keys and Past prompts sheets at
  these widths (see the Timeline, action toolbar and Composer below). Opening
  one of them from its control selects the tab and moves focus into it. Below
  1100 CSS pixels it is a
  drawer over the detail: it starts closed and closes with Escape, its ✕, a
  click outside it, or when focus or typing moves outside it. A group initially
  shows the first card with an Open link. The panes scroll independently.
  Opening a card, choosing a tab, or writing in the prompt box gives that detail
  its own URL, so the page stays on that agent when the list changes. On a narrower
  screen, a group URL shows the list and a detail URL shows the selected tab.
  Use **Back** in the phone detail header to return to Agents.
- At 1100 CSS pixels and wider, the Right Inspector is a third column beside
  the detail with its own scrollport. It opens by default at 1280 CSS pixels and
  wider and starts closed between 1100 and 1279; the **Inspector** panel icon
  shows or hides it. While the column is open, pressing Tab from that icon
  reaches **Go to inspector**, which moves focus into the column, and Escape in
  the column returns focus to the icon without closing it. Your choice lasts
  across agents until the window crosses one of these widths, which restores
  that width's default. Opening or closing it never adds
  a history entry, and the Timeline keeps its reading position and Term its fit.
  Drag the column's left edge to resize it, or focus the edge and use the arrow
  keys (with Shift for larger steps), **Home** for the narrowest and **End** for
  the widest. Escape cancels a drag. A double-click, or Enter on the edge, restores
  the default width. The column is at least 280 CSS pixels wide and leaves the
  detail at least 480. The browser remembers your width; a narrower window reduces
  what is shown without changing it.
  Opening it while **Split** is shown shows Term instead (see Split below).
- At 1100 CSS pixels and wider, **+ Start agent**, **Move**, **Close** and
  **Check launch** open task panels in the Right Inspector instead of sheets,
  so the agent list and detail stay visible and usable. A task panel replaces
  the tabs with **← Info** and the task's title, and opening one opens the
  column. Start with no agent shown uses the inspector column alone. Escape,
  **Cancel** or **← Info** returns to Info, including after Start opened over
  Reader, Keys or Prompts. Nothing in a task can be dismissed, and other tasks
  and tabs cannot replace it, while its request is in flight; a line under the
  buttons says what the task is doing. Focus stays in
  the task panel, and returns to its last control if the request fails. The
  task openers, including Dupe and Fork while they open **Check launch**, and
  the tab openers (**Send keys**, the Timeline's Reader links, Term's **All
  keys** and the Composer's past prompts) show as unavailable until the
  request settles, even if the window is resized across 720 or 1100 CSS pixels
  meanwhile. One task is shown at a time: opening another task, a Reader, Keys or Prompts
  replaces an idle one, and hiding the inspector ends it. When a task ends,
  focus returns to the control that opened it. Phones and 720-1099 CSS pixels
  keep the sheets, and Back closes them as before.
- At 1100 CSS pixels and wider, the command bar stays in view as you scroll
  either pane. It shows the configured title, serving Yinz session and Agents
  freshness. The status changes to **Refreshing…** only for a refresh you ask for,
  not for the regular updates, and the commands beside it stay in place. While no
  agent is open, the middle of the page says that the agents are still loading, that
  they could not be loaded (with **Retry now**) or that no agent is open.
  Select the Agents status to read the full title, serving session
  and connection details when the bar is compact. When there is room, the status,
  **Refresh**, **Next** and **+ Start agent** sit at the left, above the agents,
  and Push, Siri and the log-out commands at the right. **Next** opens the next
  waiting agent, and the page title keeps the attention count while an agent is open. The command bar has no **Switch group**: a
  **Tab Groups** panel above the cards lists every session's groups, with the
  same labels as the phone picker (the session line is only in accessible names
  when every group belongs to the serving session), each group's agent count and an amber
  **! N** badge for its waiting agents. The badge counts every waiting agent,
  including ones without live controls. One click opens a group. The panel
  stays pinned while its height, which is capped at about a third of the pane,
  and the group heading fit in half the list; in shorter panes it scrolls away
  with the cards. The group heading has an **All | Waiting** filter for the
  current group's cards. It survives refreshes and group changes until reload,
  and it never changes the preview, the page title, the attention count or
  **Next** or **Needs you in other groups**. An agent that stops working while you look
  at another one shows **✓ Finished** in place of **Idle**, and its group shows a
  **✓ N** count. The mark clears when you open the agent, when it works or waits again,
  and when it leaves the list. The page compares one list with the next, so it does not
  mark an agent that was already idle in its first list, one that worked and stopped
  between two updates, one that a new conversation replaced, or one that stopped
  after **Interrupt** or a card's **Esc**, unless it still worked 10 seconds later. It cannot tell why an
  agent stopped: one interrupted in the terminal is marked too. A reload clears the
  marks. Cards are more compact, with smaller
  quick keys for mouse pointers. While the mouse is over the list, the rows of
  **Needs you in other groups** also stay in place: an agent that stops waiting
  shows **No longer waiting**, and new ones join when the pointer leaves.
  **Log out** signs out this device. To revoke every sign-in, choose **Log out all**,
  then **Yes** next to **Revoke all?**.
- **Plugin sections** (`#/s/<id>` and `#/s/<id>/<path>`) appear when a
  loaded plugin registers them
  ([Adding a section](PLUGIN_SDK.md#adding-a-section)). Without any, the app
  shows no section navigation. An open page shows a new or removed section after
  a reload. Agents stays first and is the default.
  Below 1100 CSS pixels, **Menu** lists Agents and each section, and a section
  page has a header with **Back**, its label and **Menu**. At 1100 CSS pixels
  and wider, the command bar lists them after the title; a long list scrolls
  inside the bar. On a section page the bar keeps **Push**, **Siri**, **Log out**
  and **Log out all**, and omits the Agents status, **Refresh**, **Next** and
  **+ Start agent** because Agents is not refreshed there.
  Section links survive reload, browser Back and Forward, and signing in again.
  While a section's plugin is reloading or after it crashed, the section stays
  listed and its links stay valid: its page says that it cannot be shown, and
  **Reload** opens it once the plugin is back. A link to an unknown section, or
  to one whose plugin was stopped, opens Agents. A Timeline opened from a section
  shows **Back to** the section at every width. Entering a section focuses its
  main region; leaving it for Agents or a Timeline focuses the list or the
  Timeline pane. Returning to a section by Back keeps its scroll position, as
  Agents does. If a section cannot load, the page says so and offers
  **Back to Agents** and **Reload**; the cause is in the browser console.
- Choose **+ Start agent** in the command bar or **+** in the Agents header,
  even when the list is empty. Choose a provider and a registered project.
  Under **Worktree**, type to filter by branch or path. A detached checkout
  appears as **Detached HEAD**. **Create new worktree** stays first as you filter.
  If you type a new name and choose that option, **Branch name** starts with
  what you typed. You can edit it before starting the agent. Yinz uses the same
  directory and base as the command palette. Each agent opens in a fresh
  Yinz tab in the group displayed on the Agents page. After Yinz confirms a start, the
  browser remembers its provider, project and existing checkout, and later forms open
  with those that are still offered. They are kept as long as the sign-in: on the
  device if you chose to be remembered, otherwise in the browser tab. Logging out
  removes them. It never remembers a new branch name or a prompt. If you leave an
  edited form without **Cancel**, the next one in that page keeps the edits. **Start
  in active group** keeps the choices of the launch whose group closed. When the page
  shows another session’s group or has no identified group, the new tab opens in the
  serving session’s active group. The Agents page waits up to 60 seconds for the
  provider to report a conversation. It checks the launch receipt and live agent
  identity before opening the conversation. If you are typing in a form, a prompt box or
  the terminal at that moment, the page stays and a banner says that the new agent, named
  by its pane, is ready, with **Open** and **Dismiss**. If the Agents list is scrolled away
  from its banner, a message tells you about the wait and the new agent. This also applies to **Dupe** and **Fork**. At
  1100 CSS pixels and wider, the new agent opens with its prompt box focused as soon as
  it accepts messages, unless you press anything first or something else has the focus.
  Choose **Dismiss** or leave the page to stop waiting.
  While the start is on its way, the form keeps your choices, which cannot be changed
  then, and says **Starting the agent…**.
  If the response is lost, the wait expires, or the server or worker changes,
  reopen **Start agent** in the same browser tab. **Check launch** uses the
  saved submission to recover the outcome and can start another 60-second wait.
  If the outcome stays unknown after a restart, check the agent list before
  starting another agent. The original may already be running. **Forget launch**
  asks for confirmation before clearing the saved submission and refreshing
  the choices: in a sheet on narrower screens, inline in the Start panel at
  1100 CSS pixels and wider. **Cancel** keeps it available. If Yinz confirms
  the destination group closed, **Start in active group** opens a fresh
  submission for the serving session’s active group. If Yinz reports that no
  agent was started, for example because Git cannot create the branch
  `main/topic` while `main` exists, the form stays open with your choices and the
  error. Correct them and choose **Start agent** to send a new submission. A branch
  name that is already taken is not an error: Yinz adds a number, such as
  `topic-2`. If you left the form before the answer, a message says “Start agent
  did not start.” with the reason, and the next Start form in that page opens with
  your choices. It shows the reason once, until you change a field or start the
  agent. If you already reopened the form, it shows that message and your
  choices itself. Reloading the page discards them. If the failed attempt left a
  worktree or branch behind, for example because a Git checkout hook failed, the
  error names it. Yinz does not delete it: choose a kept worktree under
  **Worktree** to start the agent there. Correcting the form also works after a lost
  response: **Check launch** then says “No agent was started: preparing the
  checkout failed. Check the branch and worktree, then start again.” and
  restores the form. If that attempt's worktree or branch still exists, the message
  names it. The original Git error is shown only in the first response.
  Other failures keep **Check launch**, because an agent may be running. At 1100 CSS pixels and
  wider, an open Start panel stays open while you browse agents and groups, and
  launches into the group the list shows when you submit it.
- On phones, **More actions** offers **Dupe agent**, which starts a fresh
  conversation with the same provider, and **Fork agent…**, which lets you
  choose a different provider. At 720px and wider, the action toolbar's **Dupe**
  starts at once and **Fork ▾** lists the other providers inline. Both open a
  new tab in the source agent’s group using its directory and execution host.
  Every Dupe and Fork saves its submission in the browser tab before sending it.
  While a saved launch exists, Dupe and Fork open **Check launch** and
  **Forget launch** instead of starting another agent, so either action can be
  recovered from the same browser tab. A toolbar launch keeps its wait when the
  window narrows or when you switch the Timeline, Term or (on phones) Details tab. If a
  toolbar Dupe or Fork is sent but not confirmed, its error names the action,
  says the launch is saved and offers **Check launch**. At 1100 CSS pixels and
  wider, this recovery opens in the Right Inspector. If Yinz reports that no
  agent was started, the saved launch is cleared, the error appears where you
  started the launch, and nothing is sent again until you press **Dupe agent**
  or **Fork agent**. If the saved launch came from **Start agent**, choose
  **Edit start form** to reopen that form with the same choices.
- In a serving-session agent's **More actions** menu (phones) or action toolbar
  (720px and wider), **Move agent** (**Move**) shows its
  location and lets you choose a group and tab by name and ID. You can also
  create a tab in an existing group, or create a group and move into its first
  tab. Leave names blank to use the Yinz defaults. The pane and conversation
  stay together and the detail view stays open. **Close agent** (**Close**) shows the agent
  and location for confirmation, closes the pane, and returns to Agents. Its
  recorded history stays available. Yinz refuses a close that would also close other panes. Peer agents retain their existing controls.
  At 1100 CSS pixels and wider, Move, Close and **Check launch** stay open
  across the preview's Timeline and Term switch, and return to Info when you
  open another agent, when the agent moves to another conversation, or when it
  can no longer be managed. A reply that arrives after that never acts on
  another agent.
- **Agent detail** (`#/a/<id>?run=<run>&tab=timeline|term|split|details`): a compact
  title and labelled live state, **Back** on phones, **Agent information** (ⓘ)
  on phones or **Inspector** (the panel icon) at 720px and wider, live
  actions (**More actions** on phones, the action toolbar at 720px and wider;
  at 1100px and wider with a mouse it is compact and shares a row with the tabs when they fit)
  and the tabs: Timeline, Term and Details on phones, Timeline and Term from
  720 to 1099px, and Timeline, Term and Split at 1100px and wider.
  Agent information starts collapsed on phones. Open it for the command
  palette's agent details: the complete server
  header (by default the live identity line with provider, state, host and pane,
  then Task, Project, Location, Started and Run or Session; custom hook output
  replaces it) beside the palette's usage column, or usage errors. A narrow
  panel shows the usage summary below the details.
  At 720px and wider the Inspector's **Info** tab shows the same content without
  a size cap: a **Usage** card with weekly remaining, the 5-hour window, reset
  and stale or error notes (live agents only), **Agent information**, then
  **Run details** with **Previous run**, **Original run** and **Latest**. A
  `tab=details` bookmark opens Timeline with the Inspector on Info at those
  widths and the Details tab on phones; its URL is unchanged.
  Peer links identify the conversation in the running peer. A rename or a
  newly recorded run keeps that binding. A restart, conversation change or older
  bookmark can leave only the retained run available. Return to Agents and
  reopen the card for the current binding. Older peers without a published
  identity open directly to the stored Timeline when a run is available. When
  there is no recorded run, the card explains why live controls are unavailable.
  This labelled region scrolls when its content is long. Its open/closed choice
  survives polling, tab changes and a live agent moving to a new run; leaving
  or reloading the detail view resets it. Expanding it preserves the draft and
  reading position. A live waiting agent opens on **Timeline** when you can answer
  it there, and on **Term** otherwise. A stored run opens
  on **Timeline**. Term and Split need a live agent: a stored run (`&bind=0`),
  a gone agent, a peer that could not be verified or an unavailable scoped peer
  shows Timeline even for a `tab=term` or `tab=split` link, with Term
  unavailable. The URL keeps the requested tab, so Term or Split returns if the
  agent does. While a live link is still looking for its agent, Term shows
  "Looking for the live agent…". At 720px and wider, an agent you open keeps the
  toolbar and the prompt box in place, dimmed and without effect, until its first
  read arrives. The title and state come from its card if the card shows the same run,
  and the prompt box says **Connecting to [8]…** when that takes longer than a moment.
  Nothing calls the agent unavailable before that read. If it fails, the page says
  that it could not load the conversation, and offers **Retry** and your saved text.
  - **Timeline** keeps the newest message at the bottom unless you scroll up,
    in which case a **Latest** button appears, or **New messages** once there are
    some. If a new reply on the agent card has an earlier timestamp and lands
    out of view, **Jump to new reply** takes you directly to it when the end of
    the Timeline would miss it. Your reading position stays put until you jump.
    Sending a message also moves to the end and shows it there as
    **You · Sending…** until Yinz reports the outcome. A delivered message stays as
    **You · Sent** until the timeline has been read again. A message delivered to a
    working agent instead stays as **You · Queued** until the timeline has a new prompt
    with its text, the run changes or the agent is idle. Another prompt, such as an
    earlier message or one typed in the terminal, does not remove it. These entries belong to the page and
    are not part of the agent's record; a reload removes them. In wide windows, messages
    and the prompt box keep to a centered column. At 1100px and wider, replies fill
    that column, with lines of prose up to 88 characters wide, and your prompts are
    narrower, at the right. Prompts keep their line breaks. A divider names each day
    (**Today**, **Yesterday** or the date) and messages show only their time; hover
    over it for the full date. **Load earlier** follows
    the native `earlier` navigation. Long messages are shortened. At 1100px and wider,
    **Show the full message** opens one in place, **Show less** closes it, and
    **Open in Reader** opens it in the reader. Opened messages close when you switch
    agents or runs. In narrower windows **Read the full message** opens the reader. Tool
    groups open the tools reader, which pages through older records. Each record
    joins a call with its result: the tool, its state and duration, the command or
    file, and the output or error. Its remaining arguments are folded. Below
    720px the readers are sheets. At 720px and wider they open in the
    Inspector's **Reader** tab beside the conversation (opening the drawer
    below 1100px). The item being read is outlined, the tab shows a dot while it
    holds an item, and **Clear** empties it. The Reader keeps its item and
    loaded pages across tab switches, closing the drawer and the agent moving
    to a new run. Opening another item, Clear, or switching agents or runs
    cancels a read in progress. Narrowing below 720px moves an open Reader into
    the reader sheet when no other sheet is open. Local file
    references in agent messages, such as `src/main.rs:12` or Markdown links
    with a `#L12` fragment, open a read-only text preview of the run's file.
    Previews show the first 256 KiB of UTF-8 text beneath the run's local
    working directory and refuse symlinks. They number the lines of files with up to
    5,000, and a reference with a line, or a range such as `src/main.rs:12-20`, opens
    at its first line, marked.
  - **Term** opens an interactive xterm.js view of the live pane. Tap the
    terminal to type or paste, or use the quick keys below it. At 720px and
    wider, **All 19 keys →** beside Refresh opens the Inspector's **Keys** tab,
    so you can watch Term while sending keys. The grid scales
    to the available width, up to 18px text, and keeps the pane's original columns
    and rows. If that would make the text smaller than 10px, **Larger text** shows it
    at 11px and the panel scrolls sideways; **Fit width** returns to the whole width.
    Phones start with the larger text, and your choice lasts until you reload.
    When the output is taller than the panel, Term opens at its end, without the
    blank rows below it. Scroll up to keep an earlier row in view, also while an agent
    redraws the pane. Return to the bottom, or type, to follow the prompt.
    Colors follow the pane, including 24-bit color. With text selected, **Ctrl+C**
    copies it and clears the selection. Without a selection, Ctrl+C goes to the pane.
    On a Mac, **Cmd+C** copies and Ctrl+C always goes to the pane.
    After a mouse click on a quick key, the focus returns to
    the terminal if it came from there, so **Enter** does not press the key again.
    At 1100px and wider, one line above the terminal says where typing goes. **Type in
    terminal**, or a click anywhere in the terminal's area, moves the focus into it.
    Selecting Term does not. Inside, every key goes to the pane, including **Tab** and
    **Escape**, except **F6**, which moves the focus to the prompt box, or to the
    selected tab when prompting is disabled. From outside, Tab passes the terminal by.
    In narrower windows Tab enters the terminal, and **F6** leaves it the same way. From
    720px a line says so while the terminal has the focus.
    **Respond in terminal** opens Term with the focus in the terminal.
    Opening an older `tab=screen` bookmark also selects Term. Scrolling up in
    the desktop pane pauses Term and its input until the pane returns to the
    bottom and processes its buffered output. Large snapshots load in parts.
    Typing and quick keys become available after the final part has rendered.
    Term streams output and typing over the [terminal socket](#terminal-socket).
    It resumes from its cursor when the socket closes, and polls instead when the socket
    or the web plugin refuses the stream, or when about thirty seconds of resumes
    keep failing. A hidden page releases its stream and resumes it on return.
    The stream sends input at most
    every 12 ms, coalescing what waits, to stay within the socket's input rate. A
    read the owning screen rejects, such as one paused by desktop scrollback,
    retries every second. Polling writes input at once,
    at most every 40 ms, and reads the echo right after each write.
    Across the connection's lifetime rollover, Term keeps what you type for up to five
    seconds and sends it once the next stream has caught up. If that stream fails, Term
    drops it. Any other close drops what was not sent yet. Keys sent in the half second
    before such a close may not have arrived, so Term treats them as not sent.
    When the connection itself breaks, so are older keys if nothing arrived from the
    terminal after them, since a dead connection can stay open for minutes. If you
    pressed **Refresh** or hid the page before that, Term says so once the browser gives
    up on the old connection. Keys that rightly produced no output are then reported too.
    A failed poll pauses queued input until the terminal has caught up.
    Keys typed while the terminal takes no input are not sent, and neither is the rest
    of that burst, until you pause for a second. The end of a sentence alone could
    say something else. Term never sends them later, and says that some keys were not
    sent until the next key that is. **Escape** and **Ctrl+C** go through as soon as the
    terminal takes input again, but the keys after them still wait for the pause.
    **Refresh** ends the wait at once. When the same
    agent starts a new conversation, as after `/clear`, the focus stays in the terminal.
    A longer reconnect dims the terminal at 1100px and wider.
    If a write fails, check the terminal for
    partial input and use **Reconnect** to resume typing.
  - **Split** (1100px and wider) shows the Timeline on the left and the live
    Term on the right, so you can read messages and answer questions while
    watching the terminal and using its quick keys. Term gets three fifths of the
    width, and the Timeline at least 360 CSS pixels. Each pane scrolls on its
    own, and Term rescales to its pane. Split needs a live agent and a center
    of at least 800 CSS pixels with the Right Inspector hidden, so selecting
    Split hides the Inspector. Opening the Inspector from Split (**All 19
    keys →**, **Send keys**, a Reader item, past prompts, the Inspector icon
    or a task), or narrowing the window, shows Term in its place with the same
    live terminal and reading position, and closing the Inspector brings Split
    back. The URL keeps `tab=split` meanwhile; choosing another tab replaces it.
    At 1280 CSS pixels and wider the Inspector opens by default after a reload
    or when the window crosses into that width, so a `tab=split` link shows
    Term there until you hide the Inspector or select Split again; widening
    alone does not restore Split. Split is unavailable while a
    task in the Inspector is in progress. An unavailable Split stays focusable
    and states its reason. From 720 to 1099px a `tab=split` link shows Term.
    On phones a `tab=split` link, or a window narrowed below 720px, shows
    Timeline, with Timeline selected; widening again reconnects Term. In
    Split, **Respond in terminal** moves focus to the terminal beside it.
  - **Details** (phones; the Inspector's Info tab wider) shows run details with
    **Previous run**, **Original run** and
    **Latest**. Previous and original runs open as stored runs, marked by
    `&bind=0` in the hash: they are read without the live agent, show a
    "stored run" banner and offer no actions.
- The **Composer** has a prompt box and **Past prompts** (☰). Below 720px ☰
  opens the Past prompts sheet. At 720px and wider it shows or hides the
  Inspector's **Prompts** tab. Both have a live filter over the 500 newest distinct
  prompts, from all sessions and agents, and show the first 200 matches. Choosing a prompt adds it
  to the end of the draft on its own line and moves focus to the prompt box. A double
  press of Enter on a prompt adds it without sending it.
  The column stays open for further choices; the drawer closes. Press **Enter**
  to send the draft or **Shift+Enter** to insert a newline. At 1100 CSS pixels and
  wider, the empty prompt box names the agent's pane. **Ctrl+Enter** or
  **Cmd+Enter** also sends, with the same checks; in Term they go to the pane.
  At 1100 CSS pixels and wider, the caption beside **Send** names the key that sends.
  Click it to send only with Ctrl+Enter (Cmd+Enter on a Mac), so that Enter inserts a
  newline; click it again to go back. This browser keeps the choice and
  applies it at every width. The prompt box grows with its text, up to 40% of the
  window's height or 420 pixels in wide windows and eight lines in narrower ones, then scrolls.
  The box is empty as soon as a message is on its way, and you can write the next one. The next
  one is sent only when you press the key again after the first is delivered.
  When the key cannot send, a line above the box says why until the draft or the
  reason changes. Prompting is hidden
  when no live agent is bound and disabled with the native reason when
  `can_prompt` is false. You can send to a working agent: the message goes to its
  prompt editor and the page confirms "Sent. The agent will pick it up at its next
  opportunity.", on the queued message in the Timeline or as a notice in Term. An open
  dialog replaces the editor, so answer it first. A
  refusal caused by an unconfirmed earlier submission offers **Discard
  unconfirmed submission** (see [Prompt safety](#prompt-safety)).
  When a scoped peer is unavailable, its exact Detail link still offers its
  saved text for copying or discarding, including after reload when the first
  History or Agents request fails. A separate edit and a frozen attempt can be
  discarded independently. If an explicit retry cannot verify the peer, reopen
  the exact link once the peer returns to retry with the original submission ID.
  For an agent of the serving session that is gone, the page shows its saved text with
  **Discard**. A prompt that is still being sent shows **Sending…** there instead. Drafts
  saved before peer identity was recorded stay in browser storage without
  transferring to a peer composer.
- **Actions sheet** (phones, below 720px): **Focus on desktop** (labeled with the
  target session for peers), **Interrupt**, which sends `Esc` after you confirm
  in a second sheet, and **Send keys…** for up to eight of the native keys.
  Native code exposes no restart, close or spawn action.
- **Action toolbar** (720px and wider): a toolbar under the title row replaces
  More actions and the Interrupt confirmation sheet. It shows **Focus**
  (**Focus → <session>** for peers; unavailable when the pane cannot be
  selected), **Interrupt** and **Send keys**. The first Interrupt click turns
  it into **Cancel** and **Send Esc**. Only Send Esc sends a single `Esc`.
  Cancel, Escape inside the toolbar, a change of agent, moving focus out of
  the toolbar or clicking anywhere outside it cancels it. Switching the
  Timeline, Term or Split tab therefore cancels it too. While the `Esc` is on its
  way the button reads **Sending…** and cannot be pressed again. For
  agents in the serving session it also shows **Move**, **Dupe**, **Fork ▾**
  (an inline provider choice with **Cancel**) and **Close**. A moving line under a
  pressed control shows that it is running; the other controls stay in place. Move and Close
  open their sheets. **Send keys** opens the Inspector's **Keys** tab with all
  19 allowlisted keys. **Sequence** (the default) builds up to eight keys with
  a preview, **Clear** and **Send**, exactly as the phone sheet does.
  **Instant** sends each key as one request when you press it; keys refuse
  presses until its reply arrives, and nothing is retried. Pressed keys and
  Send keep keyboard focus while they wait, so the drawer stays open. After a
  mouse click on an Instant key, the focus stays in the pad but leaves the key, so
  **Enter** does not send it again. If the agent
  changed or disappeared, the keys are not sent, the view refreshes and a
  scoped peer is rejected. The pad is disabled and cleared while actions are
  unavailable, and switching agents clears it. Narrowing below 720px moves an
  open Keys tab and its unsent sequence into the Send keys sheet. Peers show a note that management belongs to
  their session, and stored runs and unavailable agents show no toolbar. The
  toolbar is one Tab stop; the arrow keys, Home and End move between its
  controls.

Peer Term, keys, prompts and **Focus on desktop** use the scanned session
socket and check the running Screen instance, pane, provider and conversation.
Focus also checks that the pane is selectable. It verifies the peer before
asking the desktop to reconnect by session name. The peer can still change
between verification and that reconnect. During a rename, Focus becomes
available once the peer cache contains the newly published session name.
A Focus-only failure explains the reason and leaves other live controls
available while the binding is valid. If a
key reports that the agent changed or disappeared, refresh Agents and reopen
its card. If delivery is uncertain, inspect the agent before retrying.

There is no search UI. Archived-agent search and resume are not part of this
app.

### Sign-in, storage and logout

`/login` posts `{password,label,remember}` to the native `/api/login` with
`fetch`. With **Remember this device**, the token is stored in `localStorage`
under `yinz.web.v1.token`; otherwise in `sessionStorage`, so it lasts for the
tab. Signing in removes the token from the other store. If `localStorage`
refuses the token, the app falls back to `sessionStorage` and says that the
device will not be remembered. If neither store works, the app revokes the new
session and asks you to allow site data. A `429` or `503` with `Retry-After`
disables **Sign in** and shows a countdown. If the host is too busy to finish a
sign-in, the page says so and keeps the password in the field for another try.

The token is sent only as an `Authorization: Bearer` header to same-origin
paths. It never appears in a URL, page markup or log. Any `401` clears the
token, saves the current hash (never credentials) and returns to `/login`;
after sign-in the hash is restored. When another tab removes a remembered
token, open tabs of the app also return to `/login`.

**Log out** and **Log out all** (called **Log out everywhere** in **Menu**) call the native endpoints and clear the
local token even when the request fails. If revocation was not confirmed by an
empty `204`, the notice says so. All keys use the
`yinz.web.v1.` prefix.

### Slash commands

Enter `/command` or `/command arguments` in the composer and press **Send**.
Claude, Codex and Pi receive executable input through their interactive command
parser: the command name is typed and arguments are pasted, including multiline
arguments. Yinz does not maintain a command whitelist. Available commands and
argument syntax depend on the target provider and its installed commands.
Other providers currently reject web slash input with an unsupported message.
Ordinary messages continue to use prompt submission.

Commands are delivered whether the agent is idle or working, including `/clear`
and `/new`; the agent decides what a command does during a turn. The composer
returns to idle once Yinz delivers the input and submit key. Check **Term**
for unknown-command errors, argument validation,
mode changes or dialogs; use the key controls to answer dialogs. Commands such
as `/new`, `/clear` or conversation selectors may replace the conversation; the
app refreshes the target and never redirects a saved submission to a replacement.
Text that you are typing follows (see [Target changes](#target-changes)).
A command does not wait for a normal prompt-completion hook. An uncertain retry
uses the same submission ID and inspects its retained receipt without executing
it again; nothing retries automatically.

### Prompt safety

Drafts and submissions are kept per agent identity (`id`, `kind`,
`session_id`) in `sessionStorage`. They survive a reload or a trip through
`/login` in the same tab, but not closing the tab, and they are not shared
between tabs. Every edit saves the draft. Before a prompt is sent, the app
stores the target, the frozen text and a new submission ID, then reads the
record back. The same write empties the draft. If it fails, **Send** is blocked and
the draft stays on screen for copying.

A message that was not delivered, or whose outcome is unknown, returns to the prompt
box if the box is blank. The same applies to a reload while it is being sent. Text that you typed meanwhile stays as it is and is never joined to the message.
The panel then shows the whole message: a refused one offers **Put the text back**, which adds
it above your text, and **Discard**; an uncertain one offers the choices below. A refused
message stays in the panel until you choose, also after a later send or a reload.

Only native `submitted` (prompt acceptance), `steered` (text and Enter delivered
to a working agent, not yet acknowledged) or `command_sent` (command delivery)
for the same target and submission ID
clears the attempt. An HTTP `200`
is not success on its own: native outcomes such as `timed_out` or
`status_unavailable` arrive inside a `200`. Definite failures, such as
`rejected`, `prompt_delivery: "not_sent"` or a native policy rejection
(`400`, `403`, `404`, `408`, `413`, `415`, `429`), show the reason. Uncertain
outcomes (timeouts, network errors, other HTTP errors including `401` while
sending, unreadable replies, or a reload during sending) show "Outcome unknown — check the timeline" with
**Retry same submission**, which reuses the same ID and text, and **Discard**.
A retry that a native policy rejects stays uncertain, because the first attempt
may have been delivered.
Nothing is resent automatically, including after sign-in, reload or reopening
the agent. If you have opened another agent by the time a message fails or its
outcome is unknown, a notice names the agent it was for, and its card says **Not
sent**.

A message sent while an earlier prompt to the same agent is still being delivered
is held, shows "Sending…", and follows it. The earlier prompt may come from another
tab, the CLI or an attempt discarded on this page. An idle agent must also
acknowledge the earlier prompt first; a working agent need not, because it may take
text up much later. Agents from plugin providers do not accept messages while they
work and refuse them with `rejected`. A second message with the same text as an
unconfirmed earlier submission is refused, unless the earlier one was sent to a
working agent. A message with different text replaces that submission's claim.

When a refusal names an unconfirmed earlier submission, the failure panel offers
**Discard unconfirmed submission**. It asks native to release that claim and
sends no terminal input. On success the draft stays and the panel reads
"Discarded the unconfirmed submission. Send again when ready." If no such claim
remains, the native message is shown and the button goes away. If native
refuses, for example because a newer prompt still awaits acknowledgement, the
reason is shown and the button stays. If the agent runs the discarded
submission later, that turn appears in the timeline without a submission.
Native also releases unconfirmed claims automatically once the agent settles,
so a later prompt is not blocked forever.

### Target changes

A `409`, a `target_*` outcome before delivery started, a retargeted run or a
change of the pane's agent kind or conversation disables the affected record.
The prompt is never redirected to the replacement. You choose **Use the text as
a new draft**, which sends with a new submission ID, or **Discard**. Records
from an earlier conversation of the same pane appear above the composer with
the same choices. Text that is already in the prompt box stays, below the text you bring back.
**Discard** drops the message, and leaves other text in the box.

A draft that was never sent follows a local agent to its new conversation while the
prompt box has the focus. The text, the caret and the focus do not change. If the last
message from this page was a slash command, such as `/clear`, sent within the last minute,
the draft is sent as usual. Otherwise the first **Enter** or **Send** only shows "This agent started a new
conversation." and the next one sends; a double press does not count as both. If the draft
cannot follow while you type, the rest of the sentence is held the same way. The hold survives a reload
and ends when you empty the box. A draft without the focus stays with the earlier conversation in the
panel above the composer, so the empty box cannot send it. So does a draft beside an uncertain
message, a draft for another kind of agent, and a draft for a scoped peer.

Keys and interrupts that get a `409` report that nothing was
sent and refresh the view; focus does the same for `target_changed`.

### Polling, staleness and Retry-After

Each resource has one poller with at most one request in flight; **Refresh**
joins it. When an agent card shows a reply ahead of the open Timeline for the same
run, Timeline checks the gap after any current read finishes. It follows
successive history pages while delivery advances toward the reply. If a page
makes no progress, normal polling resumes. Card updates respect retry delays.
Polling pauses while the page is hidden and refreshes on return.
Network errors, timeouts, unreadable replies and `429`/`502`/`503`/`504` back
off from 2 to 30 seconds, or follow `Retry-After` (at least one second, at
most ten minutes). Manual refresh waits out a pending `Retry-After`. Other
errors retry after 30 seconds. While a read is failing, the last data stays on
screen, dimmed, with a banner such as "Offline · updated 2m ago", or "Offline · not
loaded yet" before the first answer ("showing an earlier copy" if this tab has one). Actions
(prompt, keys, focus) never retry automatically.

App routes return `503` with `Retry-After: 5` when native agent views are
`paused` (during an update) or `unavailable`. Native dispatch failures keep
their own `Retry-After` values. Requests below `/api/plugins/<id>` go to the
plugin that registered that section, after the same sign-in check. They return
`503` with `Retry-After: 5` while that plugin reloads or after it crashes; the
rest of the app keeps working.

### Page policy

The app has no build step and loads only same-origin module scripts under the
native CSP (`script-src 'self'`, `form-action 'none'`). It uses no inline
script, inline style, `eval` or import map. Plugin sections are same-origin
modules under `/static/plugins/`, loaded on demand through the app's single
audited `import()` with the same CSP. The bootstrap is an inert JSON
script. Server-rendered `*html` fields are inserted through a single component;
every other value is rendered as text. Preact 10.29.8 with its hooks and htm
3.1.1 and xterm.js 6.0.0 are vendored as separate modules in `web/static/vendor/`, with licenses
and provenance in `VENDOR.md`.

`/static/manifest.webmanifest` declares a stable identity, standalone display,
icons and theme color. The app includes Apple Home Screen metadata, safe-area
layout, and a service worker. When disconnected, navigation shows a reconnect
page; authenticated pages, agent output and API responses are never cached.

### Push notifications on iPhone and iPad

When your browser cannot enable Push, choose **Push unavailable** or
**Push help** in the desktop command bar, or open **Menu** on a narrower screen
to see setup guidance.
On iPhone or iPad, open the HTTPS Serve URL in Safari, choose
**Share → Add to Home Screen**, and open Yinz from that icon. iOS/iPadOS 16.4 or
later is required.

Sign in, then choose **Push: Off** in the desktop command bar or
**Menu → Enable notifications** and allow the system permission prompt.
Choose **Push: On** or **Disable notifications** to turn off delivery for this
device. If a subscription check fails, **Retry Push** runs the check again.
The adjacent error button gives the reason and shows the last confirmed state
when available. Logging out revokes delivery for that sign-in.

Every unsuppressed session notification is sent, including toast-only and desktop
notifications from detached sessions, across all local sessions using the same
data directory. Notification policies still apply, including replacements. Pushes
show the originating session, title and body. Tapping opens the agent list.
The app can be closed and the phone need not keep a polling connection open.
The originating Yinz session must remain running, and its server needs outbound
HTTPS access to Apple, Google, Mozilla or Windows push services. The HTTPS web
URL still needs to be reachable when opening the notification.

Signing keys and subscriptions persist privately in `<data-dir>/web/push.json`,
shared across local sessions and restarts. No external push relay or manual key
setup is needed. Subscriptions are bound to web sign-ins: expiration, revocation,
password rotation and Log out everywhere stop delivery. Expired browser endpoints
are removed after a 404/410 response. Delivery is best effort with a bounded queue;
messages expire at the push service after one hour. Device notification settings
and network availability can affect delivery. Actual Home Screen installation and
Apple push delivery require verification on a physical iOS device.

## Talk to Yinz with Siri

Open **Siri ▾** in the desktop command bar or **Menu → Add to Siri**,
install **Talk to Yinz**, and confirm the import in Shortcuts. Return to Yinz, choose **Create pairing
link**, then **Pair this phone**. The link works once and expires after five
minutes. Say “Siri, Talk to Yinz,” then give a command.

If you installed an earlier version, reinstall **Talk to Yinz** to receive the
dictation fix. When Yinz rejects a command over 8,192
UTF-8 bytes, run the shortcut again and dictate a shorter command.

- “Find the waiting Claude agents in swamp” searches live conversations across
  visible sessions. Use a task title, project, session, or branch to narrow the list.
- “Find the agent that mentioned session renewal” searches recorded assistant
  replies. Choose a result and say “read that match” or “read its latest reply.”
- “Tell the login agent in swamp to run the tests” keeps the message while
  you choose a match. Say “two” or “the one on mobile login.” Say “more” for
  the next five choices. If nothing matches, describe the agent in your very
  next command, within two minutes. Any other command drops the message.
- “Did it reply?” checks the turn from your last send. “Continue” resumes a long
  reading. “Show me that agent” opens the selected timeline.
- “Open a new Claude agent in a swamp worktree” creates a branch and selects the
  launched conversation for “tell it” follow-ups. Add “on branch mobile login”
  to use an existing checkout. A provider can ask for workspace approval in its pane.
  If Siri reports an uncertain launch, say “check again” to check the same receipt
  or “cancel” to stop checking. The agent may already have started.

Keep the same server URL reachable from the phone. Shortcuts saves its scoped
credential and pending request in its Shortcuts folder under the device name.
If two phones share that folder through iCloud, give them distinct device names
before pairing so each uses its own credential and conversation selection.
If a run sends a command after Yinz has moved on, for example from an overlapping
run, Siri says the command was not sent. The next run finishes any command Yinz
was still handling, then asks for a new one.
**Revoke Siri access** disconnects that pairing. Expiring or revoking
the parent web sign-in also ends access. The server stores the credential hash
and dialogue in its private web directory. Pair again after signing back in.

Pairing links and paired phones follow the web listener through a session
rename. A new listener binding, including one created by a server restart,
requires pairing again. If your phone was paired before the upgrade to
listener-bound credentials, pair it once more after upgrading.

### Signing the shortcut

The signed asset ships with the builtin web app. After changing the actions in
`scripts/siri/shortcut.py`, set `SIRI_SIGNING_HOST` in the local Swamp vault
to the SSH alias of a Mac with Shortcuts. Run these commands from the worktree.

```sh
swamp vault put default SIRI_SIGNING_HOST
swamp workflow validate sign-siri-shortcut
swamp workflow run sign-siri-shortcut
```

The workflow sends the generic shortcut to the configured Mac, signs it for
anyone, and replaces the bundled file after signing succeeds.
[Apple’s Shortcuts signing guide](https://support.apple.com/guide/shortcuts-mac/run-shortcuts-from-the-command-line-apd455c82f02/mac)

## Local status and optional Serve diagnostics

```sh
yinz --data-dir PATH web status --https-port 7443
```

This local command honors `--config` and `--config-dir`, loads no session layout,
prints labeled defaults and a warning if configuration cannot be read, and clears
inherited `--remote`. It identifies the inspected data directory; password recovery
and provisioning handoff commands retain that store and explicitly supplied
`--config`/`--config-dir`. Suggested local commands quote paths literally, including
spaces and apostrophes. Keep those options when following the custom-directory
walkthrough above. It reports configured values separately from probed live
addresses and recorded startup policy, plus password state/update time and public
active-session summaries. Port 0 remains configured port 0 while the listener
reports its actual bound port. No verified listener means runtime state is unknown,
not proof that a configured server is running. Multiple listeners are reported.
Listener liveness and application readiness are separate: health can return `200`
while `Application: retrying` or `Application: failed` explains the unavailable
app. Only instance-and-session-verified records supply readiness; unverified and
legacy records show unknown. Configured-plugin diagnostics also use bounded safe
failure summaries; detailed errors remain in the local log.

The HTTPS port is the override, then `https_port_hint`, then 7443. Suggestions use
a verified backend when available, otherwise an explicitly configured-only target:

```sh
tailscale serve --bg --https=7443 http://127.0.0.1:7419
```

Only bounded, read-only `tailscale status --json` and `tailscale serve status --json`
children run; they are killed/reaped on timeout or excess output. The expected
HTTPS origin uses `Self.DNSName` without its trailing dot. Background and foreground
`AllowFunnel` booleans are matched to Web Proxy backends on every reported port,
including local aliases, IPv6 and target paths. A matching public Funnel prints a
warning and exits 1. A same-port IPv4 loopback backend (including localhost)
targeting an IPv6 wildcard listener may also reach it through dual-stack IPv4.
Status warns that reachability is unverified and exits 1 for that possible
exposure; inspect or disable the mapping before relying on privacy. This
conservative warning also occurs on IPv6-only hosts because listener records do
not establish the socket's IPv6-only setting. Unrelated mappings do not fail.
Missing/error/unsupported schemas report exposure unknown. No-match output covers only the reported device
Serve configuration, never verifies all network exposure or configures Serve.

Verified references: [Serve CLI](https://tailscale.com/docs/reference/tailscale-cli/serve),
[Serve identity headers](https://tailscale.com/docs/features/tailscale-serve), and
[ServeConfig](https://pkg.go.dev/tailscale.com/ipn#ServeConfig). The installed
1.104.5 read-only diagnostics expose Self/DNSName and TCP/Web/AllowFunnel.
Identity headers are stripped/replaced by Serve, absent for Funnel/tagged clients.
These references do not establish every deployed Host/XFF/Funnel-marker behavior.
No live proxy or phone smoke check was performed; verify the actual headers and
browser Origin against your deployment before relying on it. The Funnel-marker
request guard is defense in depth, not proof of privacy when the marker is absent.

## Testing the builtin app

Each layer has its own selected tests. Mocked layers are named as such; results
are recorded in the implementation evidence, not here.

| Layer | Command | Real | Mocked |
| --- | --- | --- | --- |
| Builtin plugin: publication, routes, replies, expiry and unload | `cargo x test -- -p yinz-builtins --features web-render --no-tests fail -E 'test(/web/)'` | The Rust `web` plugin, its actions and page rendering in the SDK harness | Every host command: `AgentView` replies, `HttpRespond`, `HttpAssets`, `HttpPublish`; timers |
| Builtin request decoding and SDK parity | `cargo x test -p yinz-plugin-host -E 'test(/web_routes/)'` | Production decoder and SDK requests and responses | Agent-view replies |
| Builtin loading | `cargo x test -p yinz-plugin-host -E 'test(migrated_builtins_load_through_the_real_host_dispatcher)'` | Host dispatcher publishing the installed `web` tree | No listener |
| Static tree | `cargo x test -p yinz --bin yinz -E 'test(/web_tests::/)'` | Shipped `web/static` files: installation, served-file allowlist and limits, page and manifest references, import graph, vendor provenance and digests, the single HTML sink, CSP-safe templates | — |
| Retained builtin assets | `cargo x test -p yinz-runtime -E 'test(nested_static_assets_survive_exchange_without_unserved_records)'` | Nested `web/static` files across installation exchange | Temporary data directory |
| Frontend logic | `node --test yinz-builtins/src/unit/web/{api,login,section,timeline,submission,push}.test.mjs` | `api.js`, `login.js`, `app-route.js`, `section-host.js`, `timeline.js`, `submission.js`, `push.js` | Injected fetch, storage, clocks, timers and section modules |
| Registered plugin sections | `cargo x integration-test -E 'test(/web_registered_sections_/)' -j 16` | The default builtin with external section plugins: both load orders, pages, assets, authenticated routes, unchanged CSP, one owner for each ID, reload, crash, unload and app reload | Scripted shell |
| Section ownership and reload order | `cargo x test -p yinz-plugin-host -E 'test(/web_section/)'` | Section registry, host dispatcher and external SDK peers, including a failed reload and a registration in `BeforeClose` | The app instance |
| Custom app sections | `cargo x integration-test -E 'test(web_sections_)' -j 16` | Listener, auth, plugin host and the SDK sections peer: sections bootstrap, nested `/static/plugins/` assets, authenticated section route, unchanged CSP | Fake PTY |
| Production HTTP | `cargo x integration-test -E 'test(web_builtin_production_http)' -j 16` | Listener, password and bearer auth, plugin host, the default builtin from this checkout in its own process, real terminals | Scripted shell |
| Clean and stale installations | `cargo x integration-test -E 'test(/web_builtin_(clean_install_without_scheme\|ignores_stale_scheme)/)' -j 16` | Default app without Scheme files, and beside a stale `web.scm` | Scripted shell |
| Rejected checkout and detached client | `cargo x integration-test -E 'test(/web_builtin_(rejected_checkout\|answers_a_launch)/)' -j 16` | Launches through Git in a real server: `launch_rejected`, its replay, one corrected agent, a worktree kept after a failed hook, and a reply after the only terminal detaches | Scripted provider executables |
| Startup recovery | `cargo x integration-test -E 'test(web_startup_)' -j 16` | Production listener/pulse/host/publication, GET/login/HEAD recovery, finite budget, real 60-second unpublished deadline, native auth/subscriptions | Disposable fault in a custom app or in the builtin's static tree; fake PTY for the custom app |
| Live update and rollback | `cargo x test -p yinz -E 'test(web_startup_live_update_)' -j 4` | Real source/destination binaries, headless inventory, paused restoration, pages/assets and existing browser identity | Disposable local installation |
| Custom app compatibility | `cargo x integration-test -- -E 'test(enabled_health_starting_rename_clear_and_terminal_usable) \| test(missing_invalid_password_then_write_binds_and_config_waits_for_next_start) \| test(web_transport_authenticated_external_fixture_and_native_frozen_site) \| test(web_sdk_authenticated_routes_pages_assets_and_failures)' -j 16` | Existing auth, permission, publication, reload/stop and startup-only configuration callers | Disposable sessions; fake PTY |
| Browser flows | `web_builtin_browser_phone_flows` and `web_builtin_browser_phone_flows_plugin_sections`, see below | Headless Firefox via Playwright, frozen pages, native login; the sections test also runs an external plugin's modules and live section routes | Agent-data API, intercepted with fixed fixtures |

The default app runs the server's executable, which in-process test sessions do
not have, so its tests use `TestRunner::start_with_plugin_server` with scripted
shells and provider executables. The production test records native behavior
rather than success paths: keys return HTTP `200` with outcome
`status_unavailable` (the pane runs a plain shell, so no agent process can be
verified and nothing is delivered); a prompt with a wrong `session_id` returns `409 target_changed` before delivery; focus returns
`{"ok":true}` with a terminal attached and `409 unavailable` "No terminal
attached" after detaching.

The browser tests need a pinned, test-only Playwright package and a Firefox
build in this worktree's `target/`. The filter selects both tests: the default
app without sections and with an external section plugin, at phone, split and desktop widths. Neither is shipped or installed with Yinz.
The test is ignored by default, so `cargo x ci check` does not run it; select it
with `--run-ignored only`:

```sh
npm ci --prefix yinz-builtins/src/unit/web/browser --ignore-scripts --no-audit --no-fund
env PLAYWRIGHT_BROWSERS_PATH="$PWD/target/web-browser" \
  node yinz-builtins/src/unit/web/browser/node_modules/playwright/cli.js install firefox
env PLAYWRIGHT_BROWSERS_PATH="$PWD/target/web-browser" \
  cargo x integration-test --run-ignored only -E 'test(web_builtin_browser_phone_flows)' -j 16
```

None of these tests uses a phone, Tailscale Serve or a real agent. Real phone
and Tailscale validation, and the cross-milestone takeover and revocation
suite, are tracked separately.

## Rust custom site

[Stage custom-web](PLUGINS.md#rust-manifest-examples) and use its file URL as
the web plugin in a new session. The [example](../example-plugins/rust-plugin-examples/src/bin/custom-web.rs)
publishes relative assets and pages during load and answers authenticated
requests by ID. It handles HEAD explicitly, parses JSON and keeps internal
errors out of responses. The native listener owns authentication. See
[configured web recovery tests](PLUGIN_TESTING.md#configured-web-recovery).
