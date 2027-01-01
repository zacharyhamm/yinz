# Plugin runners and protocol v1

A runner serves one plugin instance or named worker on Linux or macOS.
Its [manifest](#manifest) launches a v1 executable or selects a
[configured runner](#runners). Review both before use. They run as the server user.

For Rust, use the [SDK](PLUGIN_SDK.md). For wire shapes, see the
[protocol](PLUGIN_PROTOCOL.md). The [offline index](PLUGINS.md#read-offline)
in `yinz plugins docs guide` maps links to bundled chapters.

## Runner walkthrough

This parent displays its plugin ID without an SDK. Use binary stdin
and stdout and a JSON codec with exact unsigned 64-bit integers.
Register your executable in `config.kdl` before starting the session.
Use the same configuration for offline checks.

```kdl
plugin_runners {
    demo "/opt/demo/runner"
}
```

### Walkthrough manifest

Save `/demo/plugin.kdl` and create an empty `/demo/a`. The host passes
`/demo/a` as the sole argument and runs in `/demo`. This pane needs
`render`. `GetPluginIds` needs no grant.

```kdl
runner "demo"
entrypoint "a"
pane
```

### Implement the loop

Use the tags and fields in the [transcript](#golden-exchange). `take`
consumes one frame of the given type. Reject truncation, malformed input
or an unexpected role, generation, actor, grant or operation. EOF between
turns ends the process.

```text
read():
    n = unsigned_big_endian(read_exactly(4))
    require 0 < n <= 100663296 before allocating
    return parse_one_json(decode_utf8(read_exactly(n)))

send(message):
    b = encode_utf8(compact_json(message))
    require length(b) <= 100663296
    write_all(big_endian_u32(length(b)) + b)
    flush(stdout)

hello = take(Hello)
require grant 1, versions [1], public offer and limits as below
send(Ready(1, 1, runner={name:"script", version:"2"}, capabilities=["render"]))
init = take(Initialize)
require grant 2, parent role, positive generation, absolute root, entry == argv[1]
generation = init.plugin.generation
id = 2
loaded = dirty = false
text = ""
finish(Unit)
while more frames:
    c = take(Call)
    require c.generation == generation and c.exchange_id == id + 1
    id = c.exchange_id
    match c.operation:
        Load:
            send(HostCall(id, actor=c.actor, permission_id=null, command="GetPluginIds"))
            reply = take(HostReply)
            require reply.exchange_id == id and reply.next_id == id + 1
            id = reply.next_id
            if reply.reply is Err:
                fail_turn(reply.reply.Err)
                continue
            validate reply.reply.Ok as GetPluginIds success
            text = "Plugin " + decimal(reply.reply.Ok.plugin_id)
            loaded = true
            dirty = c.operation.Load.initial_render
            finish(Unit)
        Tick:
            redraw = dirty
            dirty = false
            finish(Unit, redraw)
        Render:
            finish(Frame(text clipped to the available columns and rows))
        Update, PermissionResult, RetireClient, Unload, Cancel:
            finish(Unit)
        UnloadStatus:
            finish(Status(finished=true))
        otherwise:
            abort process
```

`finish(value, redraw=false)` sends Finished with the **current** ID,
`value.Ok`, `loaded`, `render_requested` and empty output and diagnostics.
`fail_turn` instead sends `value.Err` with a string, both flags false
and the same empty ports. Neither advances the ID. No worker `busy` field.
This parent has no outstanding work or per-client caches. Accept actorless
RetireClient and UnloadStatus. Require an actor for all other supported
calls, including restored Cancel. Honor continued groups without resetting
capture budgets. Handle calls even before Load. No host calls during
Initialize or actorless operations.

### Golden exchange

One payload per line in wire order. Add the binary prefix to each, without
a newline. Hello, Initialize, Call and HostReply come from Yinz. Ready,
HostCall and Finished go to Yinz. These example identities, configuration,
dimensions and paths vary at runtime. Compare your frames with the
[test transcript](../yinz-plugin-protocol/src/unit/v1/walkthrough.jsonl).

```jsonl
{"Hello":{"exchange_id":1,"versions":[1],"limits":{"max_frame":100663296,"stderr_bound":65536,"call_deadline":30000},"host":{"name":"yinz","version":"test"}}}
{"Ready":{"exchange_id":1,"version":1,"runner":{"name":"script","version":"2"},"capabilities":["render"]}}
{"Initialize":{"exchange_id":2,"plugin":{"id":3,"location":{"File":"/demo/plugin.kdl"},"generation":7},"role":"parent","entry":"/demo/a","root":"/demo","server":{"binary":"yinz","session":null,"incarnation":null},"runner":null}}
{"Finished":{"exchange_id":2,"value":{"Ok":"Unit"},"render_requested":false,"loaded":false,"output":"","diagnostics":""}}
{"Call":{"exchange_id":3,"generation":7,"actor":{"id":2,"generation":"00000000-0000-0000-0000-000000000000"},"operation":{"Load":{"configuration":{"a":"b"},"initial_render":true}}}}
{"HostCall":{"exchange_id":3,"permission_id":null,"command":"GetPluginIds","actor":{"id":2,"generation":"00000000-0000-0000-0000-000000000000"}}}
{"HostReply":{"exchange_id":3,"next_id":4,"reply":{"Ok":{"plugin_id":3,"yinz_pid":20,"initial_cwd":"/","client_id":2,"hostname":"local","host_id":"host7","max_session_name_bytes":81}}}}
{"Finished":{"exchange_id":4,"value":{"Ok":"Unit"},"render_requested":false,"loaded":true,"output":"","diagnostics":""}}
{"Call":{"exchange_id":5,"generation":7,"actor":{"id":2,"generation":"00000000-0000-0000-0000-000000000000"},"operation":"Tick"}}
{"Finished":{"exchange_id":5,"value":{"Ok":"Unit"},"render_requested":true,"loaded":true,"output":"","diagnostics":""}}
{"Call":{"exchange_id":6,"generation":7,"actor":{"id":2,"generation":"00000000-0000-0000-0000-000000000000"},"operation":{"Render":{"rows":5,"columns":10}}}}
{"Finished":{"exchange_id":6,"value":{"Ok":{"Frame":"Plugin 3"}},"render_requested":false,"loaded":true,"output":"","diagnostics":""}}
```

Load arms a redraw. The host calls Tick, then Render if Tick requested it
and the pane has area. Resizing can also trigger Render. Keep serving
calls. Unit operations such as Tick are strings. RetireClient and
PermissionResult use single-key objects.

### Launch and conformance checklist

Skip `--handshake` because this runner omits Describe. In the configured
session, check for `Plugin` and the assigned ID. Resize, reload and stop it.

```sh
yinz plugins check file:///demo/plugin.kdl
yinz action launch-or-focus-plugin file:/demo
yinz plugins list --running --json
yinz plugins log file:/demo
yinz plugins reload file:/demo
yinz plugins stop file:/demo
```

- Validate both directions against `yinz plugins docs schema`. Check replies
  against the original command. Reject skipped, reused or wrapped IDs.
- Exercise short reads, malformed JSON and oversized headers. A decode
  error consumes the frame. Earlier failures can leave the stream misaligned.
  Retire the transport after either.
- Reserve stdout for frames. Limit display output to 16 MiB and diagnostics
  to 4 MiB. Test denial, interruption and [cleanup](#robustness) in a
  disposable session.

## Wire format

Prefix each UTF-8 JSON payload with its length as an unsigned four-byte
big-endian integer. The maximum payload is 100,663,296 bytes (96 MiB).
Use [the schema](PLUGIN_PROTOCOL.md#public-v1-json-schema) for canonical
messages, including compact byte fields and decoded limits. Rust runners
can use `yinz_plugin_protocol::frame` and `yinz_plugin_protocol::v1`. See
the [host](../yinz-plugin-protocol/src/unit/v1/host.json) and
[runner](../yinz-plugin-protocol/src/unit/v1/runner.json) message fixtures.

## Handshake

The host sends Hello with grant 1, `versions: [1]`, limits
`{max_frame:100663296, stderr_bound:65536, call_deadline:30000}` in bytes
and milliseconds, and `host: {name:"yinz",version:build}`. Ready returns
grant 1, protocol `version:1`, `runner: {name,version}` and a string array
`capabilities`. Software versions are distinct from protocol selection.
Unknown capabilities are ignored outside the reserved native namespace.
Unknown kinds, invalid selection and late or absent Ready fail startup.
The diagnostic gives the offered and selected versions, using unknown
for unreadable fields.

Hello and Ready always use JSON. To use JSON across host versions, omit
both `yinz-postcard/1` and `yinz-postcard-messages/1` from Ready as in the
[walkthrough](#runner-walkthrough). Expect JSON Initialize next.
No binary dependency or environment setting is needed.

Advertise both `yinz-postcard/1` and `yinz-postcard-messages/1` to receive
[PostcardMessages](PLUGIN_POSTCARD.md#independent-message-selection).
Current hosts send JSON Initialize if either capability is missing.
Released hosts check the first capability before the second. If you
advertise only `yinz-postcard/1`, older releases may send a family offer
(`PostcardOffer`) and wait for a reply.

Each pipe selects independent revisions for individual events, commands,
results and errors. Expect JSON Initialize
for a shared parent advertising `pipe` and all its workers, which can reply to named commands.
Also accept JSON Initialize from older hosts and hosts forcing JSON.
Reply to an offer with PostcardSelection or a valid
PostcardDecline on grant 1. After selection, use the negotiated binary
layout from Initialize through cleanup. A decline keeps the stream on
JSON. Invalid negotiation ends the process. Never retry a call on another
codec. See the [handshake transcript](PLUGIN_POSTCARD.md#handshake-and-grants)
and [message registry](PLUGIN_POSTCARD.md#envelope-1).

Each parent and worker chooses independently. Check `phase=worker_ready`
in `yinz plugins log TARGET` for each new generation. Set
`YINZ_PLUGIN_FORCE_JSON=1` before starting the server to disable offers,
or in a configured Rust runner's environment to suppress its advertisement.
See [diagnostics and rollback](PLUGIN_POSTCARD.md#diagnostics-and-rollback).

## Initialize

`Initialize` follows the handshake and binds the process to exactly one role. The host
sends it once per process.

| Field | Meaning |
|---|---|
| `exchange_id` | Current grant for the response |
| `plugin` | Plugin ID, configured location and process generation |
| `role` | `"parent"` or `{"worker":{"name":"jobs"}}` |
| `entry` | Absolute entrypoint for a configured runner. Omitted for `exec` |
| `root` | Manifest directory, also the working directory |
| `server` | Host binary and nullable session and incarnation |
| `runner` | Opaque payload, null for manifest runners |

The host supplies server metadata before evaluation. Guest configuration
cannot override it. A failed Initialize disposes the runner without Unload.

## Call model

The host initiates every exchange. Keep one call in flight. For each Call
or Initialize, use the granted `exchange_id`. Within an acting Call, send
zero or more HostCalls in series. Wait for the matching HostReply and use
its `next_id` even on an error. End with exactly one Finished on the current
grant. Never wrap IDs or send unsolicited messages.

Settle all deferred work unblocked by this delivery before returning.
For example, an Update carrying a command reply or Timer must run its
continuations and report any redraw immediately. Leave other waits pending.

### Host-call authority

Initialize, Describe, DescribeNames, RetireClient and UnloadStatus have no
acting client. A HostCall there fails the exchange. Other Calls carry the
acting client ID and nullable attachment generation. Retain both through
callbacks, even on shared instances. During unload each pending reply keeps
its own actor. Cancel restores the unload actor.

Parents and workers share one permission queue. Only the head reaches
the host. Later requests include earlier grants. A private completion
resolves the requesting work once.

### Wire values and routing

- `Call` includes the target generation, `actor` (null on pure operations)
  and `operation`. The host drops stale generations before delivery. The
  default `entry` enters the actor once and `restore` reselects a saved actor.
- `HostCall` includes the initiating actor, command and nullable `permission_id`.
  Omitting the actor selects bare scope and requires a null permission ID.
  Explicit null selects detached scope.
- `HostReply.reply` holds `Ok` with a bare payload or `Err` with a diagnostic.
  Decode the payload against the command you sent. Leave opaque JSON intact.
- `Finished.value` holds `Ok` with the [operation result](PLUGIN_PROTOCOL.md#public-v1-exchanges)
  or `Err` with a string. Report `loaded` and `render_requested` independently.
  Both must be false for Initialize, Describe, DescribeNames and errors.
  Workers include `busy`, false on error. Parents omit it.
- Keep `output` and `diagnostics` separate from rendered frames. The host
  logs both under the plugin's source identity, including on failed calls.

## Lifecycle operations

A parent must support all operations below that have no capability listed.
The host also uses [optional discovery](#manifest) before Load.

| Operation | Request fields | Result on success | Capability |
|---|---|---|---|
| `Load` | `configuration` (string map), `initial_render` | Unit | |
| `Update` | `event` | Unit | |
| `Pipe` | `message` | Unit | `pipe` |
| `Palette` | `message` | Unit | `palette` |
| `Web` | `request` | Unit | `web` |
| `Render` | `rows`, `columns` | Frame or Unchanged | `render` |
| `Tick` | | Unit | |
| `RetireClient` | `client` | Unit | |
| `PermissionResult` | `id`, `outcome` | Unit | |
| `Unload` | | Unit | |
| `UnloadStatus` | | Status with boolean `finished` | |
| `Cancel` | | Unit | |

Load with `initial_render` arms the first render. The host follows with
Tick to poll deferred work and schedule rendering. A headless plugin
never renders. The host keeps event order and renders once at the end of
a batch if any result requested it.

See [Rust UI helpers](PLUGIN_SDK.md#frames-and-helper-equivalents) for
widgets, cursor handling, images and per-client state.

## Deferred rendering

Render returns the latest frame for that client and size, or Unchanged
while work is pending. The call that completes a deferred frame must set
`render_requested` so the host calls Render again.

The [Rust SDK](PLUGIN_SDK.md#deferred-frames) handles redraws, resize and
picker callbacks for `Frame::Pending`.

RetireClient releases all frames for a client with no render recipient left.
There is no periodic tick. The host sends Tick after Load and when the
permission coordinator queues a completion for the parent. Use `SetTimeout`
for timers. The resulting Timer event arrives via Update for a parent or
Event for a worker.

## Named workers

Each parent gets one persistent process per declared worker, started
in manifest order. Workers share fixed grants and the permission queue.
Replies, timers, ticks and permission completions target one generation.
Parent disposal cancels and joins workers before replacement.

The parent and all children must advertise `workers`. Children can reach
Ready in any order. A failed handshake cancels all children and fails
the load. After all handshakes, parent Load can proceed before worker
Initialize or binding.

The host checks idle workers about every 100 ms and idle parents holding
a [command call](PLUGINS.md#call-a-command-and-read-its-reply) or
[key layer](PLUGIN_SDK.md#key-layers) every 250 ms. A parent exit releases
callers and removes layers. Otherwise the next operation detects exit.

### Worker-role operations

Workers must handle these four operations. Each result carries `busy`.
The host starts the next queued job only after a result with `busy: false`.

| Operation | Delivery |
|---|---|
| `Message` | Job name and payload with the posting client's actor |
| `Event` | Host reply or timer after attachment and permission checks |
| `Tick` | Only for this generation. V1 currently has no worker tick trigger |
| `PermissionResult` | Private reply to the worker's permission request |

For Rust, see [worker factories, jobs and replies](PLUGIN_SDK.md#named-workers).

To reject a job and continue, return success with `busy: false` and log
the reason in diagnostics. After Ready, initialization, callback, frame
or port failure retires only that worker. The host releases reservations,
logs the failure and attempts one notification. Posts fail until reload.
Workers have no unload hooks.

Live updates wait up to 60 seconds for all workers to drain before pausing
the parent. A disconnect during this wait aborts the update. A deferred
job can delay detection. Retries skip workers that finished cleanup.

## Robustness

Hello, Ready and any codec negotiation share the 30-second startup deadline after spawn.
Each call gets the advertised deadline (normally 30 seconds) plus time
spent answering HostCalls. The supervisor retains the first 64 KiB of
stderr, marks overflow and keeps draining it. Interruption kills the
process group and reaps the runner. Malformed, oversized or unexpected
frames and early exits fail the call. The host discards failed and
interrupted runners without guest cleanup.

On unload or reload an in-flight call has a separate three-second grace
period. For guest cleanup the host stops ordinary delivery and allows
two seconds to complete these steps.

1. Call Unload.
2. Poll UnloadStatus. While unfinished, deliver unclaimed and newly routed
   replies in order as Update calls under their original actors.
3. Once finished, call Cancel under the unload actor.

The host interrupts on expiry. Background jobs remain available during
shutdown until plugins finish. No hook is guaranteed after a crash or
the session shutdown deadline.

## Capabilities

Advertise supported capabilities in Ready. A missing required capability
fails startup and identifies the plugin, runner and capability.

| Capability | Use |
|---|---|
| `render` | Required for any declared pane |
| `workers` | Support both roles. Required on the parent and each child for a nonempty roster |
| `pipe` | Accept pipes. Without it, directed pipes fail and broadcasts skip this recipient |
| `palette` | Supply palette entries and handle Palette |
| `web` | Offer web routes and handle Web |
| `describe` | Confirm the effective pane declaration |
| `describe-names` | Confirm the manifest worker list |
| `agent-provider-fields/1` | Read environment templates, command declarations and mid-turn input settings in JSON [provider lists](#agent-provider-metadata) |
| `yinz-postcard/1` | Required for Postcard negotiation. Alone, it selects JSON on current hosts and may trigger a family offer on older hosts |
| `yinz-postcard-messages/1` | With `yinz-postcard/1`, accept individual message negotiation |

## Runners

`runner "exec"` runs the manifest command directly. To share a v1
interpreter, register it in `config.kdl`, a drop-in or **Configuration… →
Plugins → Plugin runners**. Select it by name in the manifest.

```kdl
plugin_runners {
    python "python3" "-m" "yinz_runner" {
        env {
            MODE "plain"
        }
    }
    tools "/opt/tools/runner" "--quiet"
}
```

Names are case-sensitive, unique and nonempty. `steel` and `exec` are
reserved. Each layer allows one block. Supply a nonempty program other
than `.` or `..`, then literal string arguments. A single optional `env`
block maps unique nonempty names without `=` to string values. Empty
arguments and values are valid. NUL, annotations, properties and other
children are invalid.

Yinz starts with no custom runners. It reads the main file, sorted site
and user `config.d` files, then layout settings. Later definitions replace
whole commands and environments. Broken drop-ins are skipped. Editor
saves preserve other names and keep runtime overrides until the disk
table changes. If saving fails, live changes remain unsaved and deferred
changes do not apply.

Registration launches nothing. Queued and running plugins and their
workers keep the runner selected at load time. Reload to use the current
registry. [Check the manifest](PLUGINS.md#check-a-manifest) offline first.

- A configured program containing `/` is absolute or relative to the
  plugin root. Bare names search the child's PATH (default `/usr/bin:/bin`).
  Empty or relative PATH components start at the root. Permission denial
  takes precedence over later misses. Format errors stop the search.
- The literal program is argv[0]. Only configured runners get the
  absolute entrypoint appended once and sent in Initialize. Yinz uses
  no shell, expansion or fallback.
- Each process gets its own group. Only stdin, stdout and stderr stay
  open. Yinz imposes no sandbox or memory limit.
- The configured environment overlays the server's. The host sets
  `YINZ_PLUGIN_ID` to the decimal plugin ID shared by parent and workers
  and `YINZ_PLUGIN_RUNNER` to the runner key, including `exec`. Use these
  for logs. Initialize establishes identity, generation and role.

For startup failures inspect `yinz plugins log TARGET`.

## Manifest

The host prepares one `plugin.kdl` per load for the initial clients.
Use a flat UTF-8 KDL file up to 65,536 bytes. Fields may appear once
in any order. Unknown fields, child blocks, type annotations and properties
outside conditional `pane` are invalid.

| Field | Meaning |
|---|---|
| `runner` | Required. Use `"exec"` or a case-sensitive configured name |
| `command` | Required for `exec` only. Program followed by literal arguments |
| `entrypoint` | Required for configured runners only. Relative file path |
| `pane` | Omit for headless. Bare `pane` always declares a pane. `pane unless="view" value="headless"` declares one unless the load configuration matches exactly |
| `workers` | Up to 16 distinct string names of 1–128 UTF-8 bytes each |
| `permissions` | Canonical [permission names](#permissions). An empty or absent list grants none |
| `agent-provider` | Relative path to a JSON descriptor for managing hooks and installing skills |
| `build` | Program and literal arguments to run before launch and reload |
| `name`, `version` | Optional metadata, one string per node |

A pane requires `render` and sets `initial_render: true`. After Initialize,
a parent advertising `describe` receives Describe with the load configuration
and must return Pane with the effective boolean. After pane confirmation
and capability checks, `describe-names` requests DescribeNames. Return Names
with the complete roster, including an empty list, in any order. Missing,
extra or duplicate names fail startup. Both calls are actorless, each with
a 30-second deadline. Without the capability the manifest alone decides.
The host starts workers before parent Load.

### Paths and validation

A `file:` URL selects a regular file named `plugin.kdl` or its directory.
The final manifest cannot be a symlink. A [Git alias](GIT_PLUGINS.md) must
select the manifest explicitly through a repository-relative `entrypoint`.
The manifest's own `entrypoint` selects the file to launch.

The manifest directory is the working directory and base for declared paths.
Local paths must resolve inside it. Git paths must resolve inside the pinned
repository, so `tools/plugin.kdl` can use `../shared/plugin.py`. Programs
without a slash use PATH. Programs containing a slash and all file fields
must use relative paths. Use Unix slashes. Backslashes are literal. Paths
cannot be empty, end in a slash or end in a `.` or `..` component. Keep
programs, paths and arguments free of NUL. Arguments preserve spaces,
order and empty strings.

Yinz follows symlinks and `..` and checks that the resolved path names a
regular file inside the allowed root. This catches mistakes. Plugins run
with your account's permissions and can access files outside that root.

A declared build can supply a missing path-based command or entrypoint.
The nearest existing parent must be a directory inside the root. Each
missing name must fit that directory's filename length limit. A dangling
symlink or `..` through a missing directory does not qualify. Path-based
build programs and provider files must already exist. The host revalidates
after the build and before launch.

For Rust callers, [parse_manifest and validate_manifest](../yinz-config/src/plugin_manifest.rs)
check source text and parsed KDL respectively. [read_manifest](../yinz-config/src/plugin_manifest/file.rs)
also checks file paths. Pass the selected filename and optional Git root
independently, both relative to cwd unless absolute. Results describe the
filesystem at check time. See the [manifest path tests](PLUGIN_TESTING.md#manifest-paths).

### Agent provider metadata

Pass `--agent ./plugin.kdl` or its directory to each `yinz hooks install`,
`status` and `uninstall`. The default `all` covers only builtins. These
commands validate up to 65,536 bytes of `AgentProvider` JSON at the
relative `agent-provider` path without building or launching the plugin.
`yinz skills install --agent` takes the same path and installs into the
directory that the provider's `skills` declares.
See the [repository example](AGENT_CLI.md#manifest-agent-plugins).

At runtime a shared plugin with `RunCommands` can send `RegisterAgentProvider`
or `RegisterProjectProvider`. Registrations expire with the generation.
Project providers have no offline descriptor.

[Environment templates](AGENT_CLI.md#options-in-the-environment),
[command declarations](AGENT_CLI.md#slash-commands-and-resets) and
[mid-turn input settings](AGENT_CLI.md#input-during-a-turn) may be new to a
plugin that lists providers. A JSON runner that rejects unknown fields keeps
working, because Yinz omits `model_env`, `effort_env`, `permission_env`,
`slash_commands`, `reset_command`, `mid_turn` and `clear_key_mid_turn` from
its replies and events. Advertise `agent-provider-fields/1` in Ready to
receive them. Registering a provider with these fields needs no capability.
Postcard runners select this
[per message](PLUGIN_POSTCARD.md#agent-provider-fields).

### Configured runner example

Register `python` as a v1 runner supporting `workers` and `render`.
Place `plugin.py` and `provider.json` beside `plugin.kdl`.

```kdl
runner "python"
entrypoint "./plugin.py"
pane unless="view" value="headless"
workers "index" "refresh"
permissions "ReadFiles" "PluginData"
agent-provider "./provider.json"
name "Project tools"
version "1.0"
```

### Exec with build example

Use a standalone Cargo project in the manifest directory. The server
needs Cargo on PATH. The binary must speak v1 and advertise `render`.

```kdl
runner "exec"
command "./target/release/my-plugin" "--mode" "stdio"
build "cargo" "build" "--release" "--bin" "my-plugin"
pane
permissions "ReadApplicationState"
name "My plugin"
version "1.0"
```

For a prebuilt binary, omit `build` and set `command` to the executable.

### Workspace member example

For `plugins/my-plugin` in a Cargo workspace, put an executable `build.sh`
beside `plugin.kdl`. It copies the binary into the manifest directory.

```kdl
runner "exec"
command "./bin/my-plugin" "--mode" "stdio"
build "./build.sh"
pane
```

```sh
#!/bin/sh
set -eu
cargo build --release --bin my-plugin
mkdir -p bin
tmp=$(mktemp ./bin/my-plugin.XXXXXX)
trap 'rm -f "$tmp"' EXIT
cp ../../target/release/my-plugin "$tmp"
chmod +x "$tmp"
mv -f "$tmp" ./bin/my-plugin
```

Adjust the source for your workspace. Renaming a temporary sibling
publishes the new executable atomically while the old one runs.

Yinz runs literal arguments in the physical manifest directory. Slashless
programs use PATH. Each new launch, later client instance and reload
builds again. Initial peers share a build. One server serializes builds
of a manifest through peer startup. Focus skips the build.

Builds time out after 600 seconds. Stop and shutdown terminate the build's
process group. Yinz logs bounded stdout and stderr even on success.

During reload, the plugin keeps serving until the build passes and Yinz
validates the launch. A second reload during a build is refused. Build
failure preserves the old instance but can leave files behind. Guest
initialization can still fail after the switch. Check [logs](PLUGINS.md#read-runtime-status).

## Permissions

Use the exact [Permission list](PLUGIN_PROTOCOL.md#sdk-notation) under
`type Permission` in `yinz plugins docs protocol`. Manifest and wire names
use `ReadFiles` and `RunCommands`. Authoring tools can display `read_files`
and `run_commands`. These snake_case labels are invalid in `plugin.kdl`.

A manifest grants exactly the listed permissions at load, without a
prompt. The host checks every plugin command against those grants.
Runtime requests for subsets, including the empty set, receive a private
Granted result. A request containing any undeclared permission receives
Denied for the whole request. Neither result changes the grants. The host
rejects `GrantPluginPermissions` even when a builtin sends it. To change
a plugin’s permissions, edit `plugin.kdl` and reload the plugin.
