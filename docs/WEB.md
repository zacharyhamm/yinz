# Native web listener

Web access is disabled by default. See [Manage agents from a browser or
phone](features/web.md) for setup and day-to-day use. The listener owns
request validation, sign-in, session revocation, health checks and public
assets. A plugin handles authenticated application routes.

## Local startup and smoke test

To test this checkout, install the binary and frontend together. Use a
private directory to keep this password and configuration separate.

```sh
umask 077
smoke=$(mktemp -d)
mkdir "$smoke/config"
cargo x install "$smoke/yinz" --profile dev --data-dir "$smoke/data"
"$smoke/yinz" --data-dir "$smoke/data" set-password
printf '%s\n' 'web { enabled true; address "127.0.0.1"; port 7419; }' > "$smoke/config/config.kdl"
"$smoke/yinz" --data-dir "$smoke/data" --config-dir "$smoke/config" --session web-smoke
```

In another terminal check that the expected session owns the port,
then open `http://127.0.0.1:7419/` and sign in.

```sh
curl -i http://127.0.0.1:7419/healthz
curl -i http://127.0.0.1:7419/
```

Use 12 or more Unicode characters, up to 1024 UTF-8 bytes. Scripts
can supply one line via `--password-stdin`. Keep passwords out of
command arguments. [Password changes](features/web.md#manage-sign-ins)
apply immediately to all local servers using the same data directory.

Changes to `web` apply at the next session start. Only `https_port_hint`
is read directly by `yinz web status`.

## Listener ownership and recovery

Use `yinz web status` on the server machine with your original
`--data-dir`, `--config` or `--config-dir`. Check **Application** as
well as the responding session. A healthy HTTP listener can return
`200` on `/healthz` while the app returns `503` on `/`.

- **No listener.** Check that the session started with web enabled and
  that a valid password exists. Replace invalid password files through
  `set-password`. Keep the data directory's `web/` private. Do not
  remove its persistent `.lock` while in use.
- **Wrong session.** An occupied port leaves other sessions waiting.
  Another session can take over after shutdown or during an update.
  Verify the process before configuring a proxy. Another local user
  could bind a free port first.
- **Starting or retrying.** Pages remain hidden until the selected
  plugin finishes loading and publishes a nonempty site. The listener
  allows 60 active seconds to publish and retries after 1, 5 and 30
  seconds. A minute of readiness restores the retry budget. Check the
  local session for a pending permission prompt.
- **Failed.** Check permissions, the local log and installed frontend
  under `plugins/builtins/web/static/`. After correcting the cause,
  reload the plugin. A deliberately stopped plugin needs `start`.

```sh
yinz --session SESSION plugins reload web
yinz --session SESSION plugins start web
```

Choose the appropriate command, keep any original selectors and replace
`web` with your configured alias or location. Reloading the plugin keeps
browser sign-ins and push subscriptions. It cannot apply a new `web` block.

Status compares private `web/listeners/` records against loopback health
responses. Both the session and instance ID must match to verify startup
settings and readiness. A failed probe alone cannot prove a record stale.
Configured port 0 means the listener chooses a port. Look for the actual
bound address in status.

## HTTP policy and optional tailnet access

Keep the listener on loopback on a trusted machine. For a private
HTTPS endpoint, review `yinz web status --https-port 7443` and the
installed `tailscale serve --help`. An example mapping is

```sh
tailscale serve --bg --https=7443 http://127.0.0.1:7419
```

**Never enable Funnel.** Verify actual proxy headers, browser Origin,
tailnet access and the process behind the port before relying on access
controls. The [request policy](../yinz-web/src/policy.rs) enforces these
checks.

- Host must occur once and identify loopback, a `.ts.net` host or an
  exact `allowed_hosts` entry. A Funnel marker rejects the request.
- POST and WebSocket upgrades reject cross-site fetches. Origin must
  match the host and port (HTTP for loopback, HTTPS otherwise), a loopback
  proxy's HTTPS `X-Forwarded-Host` or an `allowed_origins` entry. POST
  also requires `application/json`.
- `tailscale_users` additionally requires a listed `Tailscale-User-Login`
  from a loopback peer. Direct loopback GET health probes without
  forwarded or Tailscale headers bypass only this identity check.
  `X-Forwarded-For` never identifies a client for rate limiting.

Yinz applies a content security policy and disables caching of API
responses. Frozen assets use revalidation, strong ETags and conditional
`304`. Parser failures can close a connection before Yinz applies headers.
The listener adds neither CORS nor HSTS.

## Local status and optional Serve diagnostics

`yinz web status` inspects local settings and runs read-only Tailscale
status commands. The HTTPS port comes from `--https-port`, then
`https_port_hint`, then 7443. Treat configuration-only suggestions as
unverified until a live listener matches.

A matching Funnel mapping or a possible IPv4 mapping to an IPv6 wildcard
listener warns and exits 1. Inspect or disable the mapping. Unknown
exposure or no match cannot establish privacy. The checks cover only
the reported Serve configuration. See
[Serve identity headers](https://tailscale.com/docs/features/tailscale-serve).

## Bearer sessions and native endpoints

`POST /api/login` accepts up to 4096 bytes of JSON. The label is limited
to 128 bytes. A blank or omitted label falls back to a sanitized User-Agent
or `Browser`.

```json
{"password":"from your secret provider","label":"My phone","remember":false}
```

Login returns `200` with a token and a public session object. Send one
`Authorization: Bearer TOKEN` header on authenticated HTTP calls. Cookies
and query parameters do not authenticate. The listener gives plugins
only the public session ID and label.

| Endpoint | Result |
| --- | --- |
| `GET /api/session` | ID, label, creation, activity, idle and absolute expiry times in Unix milliseconds |
| `POST /api/logout` with `{}` | Revoke this sign-in and return `204` |
| `POST /api/logout-all` with `{}` | Rotate the verifier, revoke every device and return `204` |

The private `web/sessions.json` stores token hashes and at most 16
sessions. A new login evicts the least recently seen. Idle expiry is
12 hours or 14 days with **Remember this device**. Absolute expiry
(`session_days`, default 30) always applies. Activity timestamps can
lag by up to a minute.

| Error | Recovery |
| --- | --- |
| `400 invalid_request` | Check JSON, duplicate or unknown fields, types, size and control characters. |
| `401 invalid_credentials` or `unauthenticated` | Check the password or sign in again. |
| `429` | Wait for `Retry-After`. Login failures have per-client and global limits. |
| `503 no_password` | Set a valid password on the server. |
| `503 session_store_busy` | Retry login after lock contention clears. |
| `503 session_store_unavailable` | Check storage and permissions. For a corrupt store, revoke all sessions or replace the password. |

### Terminal socket

`GET /api/agent/term/socket` upgrades to a WebSocket that streams one live agent's
terminal frames and carries its input. It replaces terminal polling when the active
web plugin allows it, and the polling routes remain the fallback.

To request raw output, open `GET /api/agent/term/socket?output=binary-v1`
on **each** connection, including reconnects. Exactly one decoded `output`
parameter with that value selects binary frames. Missing, unknown or
repeated values select JSON text with base64 in `terminal.data`. Older
servers ignore the hint. Accept text even when requesting binary. If
streaming is unavailable or refused, poll `POST /api/agent/term`.

The browser sends a version 13 upgrade without credentials. It must
pass the Origin and fetch checks. A bad Origin returns `403` and an
invalid upgrade returns `426`. Send the first text message within five
seconds or half the idle timeout, whichever is shorter. This strict JSON
hello takes only the token, agent and optional `after`. Keep credentials
out of the URL.

```json
{"token":"yzw1_...","agent":{"id":"...","kind":"codex","session_id":"..."},"after":"3:1024"}
```

The listener authenticates the token, charges one API request and
dispatches `POST /api/agent/term/stream` with `{agent, after}`. The plugin
admits reads by returning a terminal frame. Grant writes separately
with `"input": true`. Streamed I/O then goes directly to the owning
screen, bypassing the plugin's polling routes. Only grant access that
those routes would allow. Replacing a default SDK polling route disables
its corresponding stream permission unless you supply a custom gate.

Only an explicit boolean `true` on the admission frame authorizes socket
input for this connection. Otherwise send each write to
`POST /api/agent/term/input` for authorization. Hello, input and errors
always use JSON text. The listener rejects extra hello or input fields.

| Message | Behavior |
| --- | --- |
| `{"type":"frame","terminal":{...}}` | Text uses the polling frame. Binary uses the header below. Only the first frame carries the input grant. |
| `{"type":"input","data":...}` | Send the polling input request's data on a writable stream. |
| `{"type":"error","source":"read","outcome":"...","message":"..."}` | Read failure before close. A write failure uses `"source":"input"`. |

#### Binary output

Each update, including admission, occupies one binary WebSocket message.
Read the first four bytes as an unsigned big-endian length, then that many
bytes of UTF-8 JSON. The header omits `terminal.data`. All remaining
bytes are verbatim terminal output, possibly empty. The header limit is
1 KiB and the whole message limit is 4 MiB including the prefix, allowing
for plugin replies. The listener still limits incoming messages to 64 KiB.

For example, prefix this one-line header with `00 00 00 a8` (168 JSON
bytes). Append `00 ff 1b 5b` for arbitrary output or nothing for an empty
update. JSON key order is immaterial.

```json
{"type":"frame","terminal":{"cols":120,"rows":40,"cursor":"abc:1024","snapshot":false,"snapshot_continues":false,"supports_kitty_keyboard_protocol":false},"input":true}
```

Feed bytes to xterm in order. A character or escape can span updates.
Reset and resize on `snapshot`. Preserve the grid through continuation
parts and wait for the live read after the final part, even if empty,
before enabling input. Resume with the last **applied** cursor, waiting
for pending writes to finish. A stale cursor can produce a fresh snapshot.
See [compatibility checks and measurements](WEB_TERMINAL_RESULTS.md).

#### Limits and reconnects

Every read and write checks the agent. A separate session and update
check runs every five seconds without renewing the sign-in. A session
may have four sockets, with 16 total. Each keeps the connection's
five-minute lifetime. The server pings at half the idle timeout and
drops stalled peers after six ping periods.

Input is ordered, at most 100 messages per second (burst 200), with
64 queued. A failed write drops later input. Oversized incoming messages can
drop the connection without a close frame. Queued input can still reach
the pane across a normal close. Never automatically replay sent input.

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

The default `web` alias runs the builtin Rust plugin headlessly. It
publishes `/`, `/login` and the installed `/static/` tree. Only the
static files are separate from the binary. Customize the title with 1–64
characters, excluding blank titles and control characters. Retain
`shared true` when replacing the default alias.

```kdl
plugins {
    web location="yinz:web" {
        shared true
        title "Agents"
    }
}
```

### What the app offers

See the [browser guide](features/web.md) for agent views, approval forms
and actions. These routes also work after signing in again.

- `#/` lists live agents from the serving session and cached local peers.
- `#/a/<id>?run=<run>&tab=timeline` opens a run. Other tabs are
  `term`, `split` and `details`. **Details** opens **Inspector → Info** on
  wide screens. Both show [plugin fields](features/web.md#customize-the-app)
  for the current live run, grouped by section. Older runs are read-only.
  A linked card can [register an Inspector tab](PLUGIN_SDK.md#adding-an-inspector-tab)
  with `inspector_label`. The app calls the section's `mountInspector` on
  selection and aborts its signal and runs cleanup when the view closes.
  The selected tab follows matching live agents without changing the URL.
- `#/s/<id>` and `#/s/<id>/<path>` open
  [plugin sections](PLUGIN_SDK.md#adding-a-section) from **Menu** or
  the wide-screen command bar. Agents refreshes the section directory
  on list reads. Reloading or crashed sections keep their links. Stopped or
  unknown sections return to Agents.

Peer actions verify session, pane, provider and conversation. Focus also
checks selectability and may lag a rename until the cache refreshes.

**Term** uses the [terminal socket](#terminal-socket) with polling as a
fallback. Input pauses during incomplete snapshots. On macOS Cmd+C
copies and Ctrl+C goes to the pane. Elsewhere Ctrl+C copies a selection
or goes to the pane if there is none.

### Sign-in, storage and logout

The browser stores the token in `sessionStorage` unless you choose
**Remember this device**, which uses `localStorage`. If persistent
storage fails, the app falls back to tab storage and warns you. If
neither works, it tries to revoke the sign-in. A `401` returns you to
`/login` with the current route saved.

Logout clears the local token even if the server cannot confirm
revocation. If that happens, revoke sessions from the server.

### Slash commands

Send `/command` or `/command arguments` to Claude, Codex or Pi. Yinz
types the command name and pastes arguments, including multiple lines.
The provider decides which commands work during a turn. Check **Term**
for results or dialogs. Commands such as `/clear` may replace the
conversation. Retrying the same submission checks its receipt.

### Prompt safety

Before sending, the app stores and verifies the text, submission ID and
target (agent ID, kind and conversation) in `sessionStorage`. A storage
failure blocks sending and leaves the [draft](features/web.md#send-prompts-and-recover-drafts)
available for copying.

Only `submitted`, `steered` or `command_sent` with a matching target and ID
clears the attempt. HTTP `200` alone cannot confirm delivery. Prompts,
keys and focus never retry automatically. **Retry same submission** reuses
the ID and text. A failed retry cannot prove the first attempt failed.
**Discard unconfirmed submission** releases the claim without typing
into the pane. The earlier message could still run.

### Target changes

A changed target disables the old submission. **Use the text as a new
draft** assigns a new ID on send. Otherwise discard it. A focused,
unsent local draft can follow the same provider into a new conversation.
The first Send warns and the next confirms, except after a slash command
from this page within the last minute. Unfocused drafts, peer drafts
and drafts beside uncertain messages stay with the old conversation.

### Polling, staleness and Retry-After

Polling pauses while hidden and resumes on return. Failing reads leave
the latest data dimmed with a warning. Transient failures back off from
2 to 30 seconds. A `Retry-After` delay of 1 second to 10 minutes also
applies to manual refresh. Unavailable agent views and reloading
section routes return `503` with `Retry-After: 5`.

### Page policy

The frontend uses same-origin modules, including plugin sections, under
`script-src 'self'` and `form-action 'none'`. The service worker provides
a reconnect page. Authenticated pages, agent output and API responses
stay out of its cache. See [frontend dependencies and licenses](../yinz-builtins/assets/plugins/web/static/vendor/VENDOR.md).

### Push notifications on iPhone and iPad

After [Home Screen setup](features/web.md#enable-push-notifications),
open **Menu** for troubleshooting or **Disable notifications**.
**Retry Push** repeats a failed subscription check.

- Running sessions sharing the data directory can send alerts even
  while detached and with the app closed. [Notification policies](NOTIFICATIONS.md)
  apply before delivery. Push shows the session, title and body.
- The server needs outbound HTTPS to the browser's push service.
  Delivery is best effort. Queued messages expire after an hour.
  Check device settings and verify delivery on a physical device.
- The private `<data-dir>/web/push.json` stores signing keys and
  subscriptions. Sign-in expiry, revocation or password rotation ends
  delivery. HTTP `404` or `410` removes expired browser endpoints.

## Talk to Yinz with Siri

[Pair the shortcut](features/web.md#use-siri), then say “Siri, Talk to
Yinz.” Each command accepts up to 8192 UTF-8 bytes.

| Example | Result |
| --- | --- |
| “Find the waiting Claude agents in swamp” | Filter by task, project, session or branch. |
| “Find the agent that mentioned session renewal” | Search recorded replies. Say “read that match” or “read its latest reply.” |
| “Tell the login agent in swamp to run the tests” | Keep the message while choosing a match by name or number. Say “more” for the next five. |
| “Did it reply?” | Check the last send. Say “continue” to resume reading or “show me that agent” to open the timeline. |
| “Open a new Claude agent in a swamp worktree” | Create a branch or add “on branch mobile login” to select a checkout. Say “check again” for an uncertain launch. |

If no target matches a message, identify the agent in your next command
within two minutes. Another command drops the pending message.

Shortcuts stores its credential and pending request under the device name.
Give phones distinct names if they share an iCloud Shortcuts folder.
Keep the same server URL reachable. Pairing survives a session rename
but ends when the listener rebinds or the parent sign-in expires.
**Revoke Siri access** disconnects just this pairing.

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

## Testing the builtin app

See [builtin web app tests](PLUGIN_TESTING.md#builtin-web-app) for
Rust, Node, HTTP and Playwright checks. Browser emulation does not
verify a physical phone, Safari push delivery or a live Serve proxy.

## Rust custom site

[Stage custom-web](PLUGINS.md#rust-manifest-examples) and set
`web { enabled true; plugin "file:/absolute/path/to/custom-web/plugin.kdl"; }`
before starting a new session. The [example](../example-plugins/rust-plugin-examples/src/bin/custom-web.rs)
publishes relative assets and pages during load and answers authenticated
requests by ID. It handles HEAD explicitly, parses JSON and keeps internal
errors out of responses. The native listener owns authentication. See
[configured web recovery tests](PLUGIN_TESTING.md#configured-web-recovery).
