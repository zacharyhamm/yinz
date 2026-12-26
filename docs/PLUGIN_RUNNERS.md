# Plugin runners and protocol v1

For runnable exec programs see [Rust manifest examples](PLUGINS.md#rust-manifest-examples). They require no interpreter registration or builtin runner dependency.

The engine-free Yinz protocol crate defines the typed command, event and reply codecs.
The [Rust SDK](../yinz-plugin-sdk/src/lib.rs) (#410, #411, #412) runs a public v1
parent and named workers with synchronous hooks and optional owned callbacks. Its
[session-free test host](../yinz-plugin-sdk/src/testing.rs) uses the same driver.
See [dependencies and native checks](../yinz-plugin-sdk/DEPENDENCIES.md).

Linux and macOS sessions load manifest parents.
[PLUGINS.md](PLUGINS.md) covers selection, reload and stop. See the
[Rust clock](PLUGINS.md#rust-clock) for a working SDK pane. Start with the
[runner walkthrough](#runner-walkthrough). In an installation use
`yinz plugins docs guide` for the complete clock, `yinz plugins docs sdk`
for [Rust and Harness](PLUGIN_SDK.md#rust-sdk), and `yinz plugins docs protocol`
for the [public schema and commands](PLUGIN_PROTOCOL.md).

A *runner* is a supervised child process that runs one plugin instance or one
named worker of that instance. The host talks to it over the protocol below.
External plugins use protocol v1.

In the original design sections, markers include **Decision** (settled;
implementing issues follow it) or **Open** (not settled; the item names its
default and the issue that settles it). Sentences labelled *Today* describe the
source at commit f6559250e. They are facts, not decisions.

**Decision** (Q1): there is no throwaway spike. Evidence that the contract works
comes from the #397 conformance fixture runner, driven by #401 through the real
host.

## Runner walkthrough

Build a small parent without an SDK. It displays its plugin ID. Use
binary stdin and stdout, a JSON codec with exact unsigned 64-bit integers
and a trusted executable at `/opt/demo/runner`. Register it in the
session's `config.kdl` before starting the session (see [Runners](#runners)
for layering). Use the same config for offline checks.

```kdl
plugin_runners {
    demo "/opt/demo/runner"
}
```

### Walkthrough manifest

Put this in `/demo/plugin.kdl`. Create a regular entry file `/demo/a`
(an empty file suffices for this fixed display). The host appends its
absolute path as the sole argument and runs in `/demo`. This pane needs
`render` only, with no workers or host grants. GetPluginIds is unrestricted.

```kdl
runner "demo"
entrypoint "a"
pane
```

### Implement the loop

Use these constructors with the exact nesting and field spellings in the
transcript below. `take` requires the indicated outer tag and consumes
one frame. Fail closed on malformed input, wrong role, generation, actor
presence, grant, unexpected operation or truncation. Between turns EOF
ends the process. Send nothing on startup until Hello arrives.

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
dimensions and paths vary at runtime. The [companion golden](../yinz-plugin-protocol/src/unit/v1/walkthrough.jsonl)
uses #397 [host](../yinz-plugin-protocol/src/unit/v1/host.json) and
[runner](../yinz-plugin-protocol/src/unit/v1/runner.json) variants. Those
files are independent cases. Here the manifest replaces the opaque
Initialize runner object with null, paths name the demo, one actor stays
attached, capabilities narrow to render and grants and results form a session.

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

Load arms the redraw. The host schedules a Tick after Load and uses the
Tick result to request Render for a pane with area. A Load flag alone
cannot do this. A resize can independently cause Render. Keep serving
calls after the first frame. With no pending tasks, accept Unload and
Cancel with Unit. For UnloadStatus return `{"Status":{"finished":true}}`
in `value.Ok`. Unit operations such as Tick are strings in `operation`.
RetireClient and PermissionResult use a single-key object. Ignore their
payloads in this stateless example.

### Launch and conformance checklist

Run `yinz plugins check file:///demo/plugin.kdl`. Skip `--handshake` for this
minimal runner because that optional probe requires Describe. In the
configured session run `yinz action launch-or-focus-plugin file:/demo`.
Expect `Plugin ` followed by the assigned ID. Inspect `yinz plugins list --running --json` and `yinz plugins log file:/demo`. Try resizing, then
`yinz plugins reload file:/demo` and `yinz plugins stop file:/demo`.

- Validate payloads in both directions against the schema that
  `yinz plugins docs schema` prints for the installed version. Check command-selected
  replies separately. Reject skipped, reused or wrapped IDs and surplus output.
- Exercise short reads, malformed JSON and oversized headers. A JSON decode
  error consumes the full frame. Earlier read, size or allocation errors
  can leave the stream misaligned. Retire a broken transport in either case.
- Keep stdout exclusively for frames, display within 16 MiB and logs within
  4 MiB. Only 64 KiB of stderr is retained. Never depend on a later Tick
  to settle work already delivered. Check denial and cleanup paths.
- Respect 30-second calls. Only synchronous host handling extends the
  deadline. Test interruption and hangs with a disposable session. The
  host kills the process group and reaps the runner on interruption or
  timeout. Never reuse a failed process or depend on cleanup after failure.
  See [robustness](#robustness) for the separate unload budgets.

## Wire format

The shared `yinz_plugin_protocol::frame` module provides checked header and
total-size operations for incremental receivers, blocking byte and JSON I/O,
and bounded JSON encoding. The
public serde contract lives in `yinz_plugin_protocol::v1`. See the [host](../yinz-plugin-protocol/src/unit/v1/host.json) and [runner](../yinz-plugin-protocol/src/unit/v1/runner.json) goldens.
Each frame starts with an unsigned four-byte big-endian payload length. The
inclusive encoded JSON payload limit is 100,663,296 bytes (96 MiB). The maximum
complete frame is 100,663,300 bytes including the prefix. The worker keeps up to
64 KiB of stderr and uses a 30 s call deadline (`yinz-plugin-host/src/plugin_process/client.rs`).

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

## Initialize

`Initialize` follows `Ready` and binds the process to exactly one role. The host
sends it once per process.

| Field | Meaning | Status |
|---|---|---|
| `plugin` | Identity: plugin id, location (as configured) and generation. A worker's generation is its own, distinct from its parent's and siblings'. | **Decision** |
| `role` | `parent`, or `worker {name}`. | **Decision** |
| `entry` | For configured runners, the absolute path resolved from the manifest's `entrypoint` relative to the selected manifest directory. Absent for `exec`. | **Decision** |
| `root` | For manifest runners, the selected manifest directory, which is also their working directory and base for relative manifest paths. A separate pinned Git root supplies containment for Git manifests. | **Decision** |
| `server` | Host-supplied binary and explicitly nullable session and incarnation. | **Decision** |
| `runner` | Runner payload, opaque to the host. | **Decision** |

**Decision**: server metadata is supplied by the host before evaluation and
cannot be replaced through guest configuration or the runner payload
(`yinz-plugin-host/src/plugin_process/CLAUDE.md`, Host authority).

**Decision**: `Initialize` evaluates the entry and has no host-call authority. A
`HostCall` during `Initialize` is refused with a diagnostic and `Initialize`
fails. *Today* module evaluation runs with `with_runtime(false)`
(`yinz-plugin-host/src/plugin_process/mod.rs`). Its result carries captured output and
diagnostics like every call result.

**Decision**: a failed `Initialize` disposes the process. The host does not send
`unload` to an instance that never initialized.

## Call model

**Implemented (#411)** · In Rust, ordinary hooks see the delivery before
matched callbacks run under their original actors. Command and web results
echo a reserved context entry. Picker and private permission completions use
separate request IDs. Timers retain confirmed host sleeps through early
hints. In the parent, a returned callback error is reported once on the next Call, which
skips guest entry. The host may dispose instead. Only explicitly marked
command, web and timer waits delay unload. The host can interrupt before
Cancel. See the [Rust SDK contract](../yinz-plugin-sdk/src/lib.rs).

**Decision** (Q4): the protocol is strictly host-driven, for parent and worker
roles alike. A runner writes a frame only while a call is in flight: zero or more
`HostCall` frames, then exactly one `Finished`. Between calls a runner cannot wake
the host.

**Decision**: every call settles, before it returns, the deferred work that its
own delivery unblocks: a host reply or `Timer` event delivered by `update`, a
`pipe`, `palette` or `web` message, a `permission-result` outcome, or a worker
`message` or `event`. The call reports any render request that results in its own
`render_requested`. A runner must not hold such work back for a later `tick`.
Work that nothing delivered unblocks stays pending until a later call settles it.
**Decision**: every `Call` names its operation, its acting client and the
generation it is addressed to. A call addressed to a stale generation is dropped
by the host before it is sent.

**Decision**: host calls nest inside a call. A `HostCall` carries the command,
the acting client it acts for and an optional permission-request id. The runner
waits for the matching `HostReply` before it continues.

**Decision**: the acting-client invariants of
`yinz-plugin-host/src/plugin_process/CLAUDE.md` apply to every runner unchanged:

- A host call acts for the client the call names, or for the client a deferred
  continuation retained. It never acts for the instance's map owner.
- A shared plugin has one instance for the session, but each command and each
  deferred continuation keeps the client that caused it.
- Parent and worker instances share one permission coordinator. Only its queue
  head reaches the host, later requests include earlier grants, and a private
  completion resolves the requesting work exactly once.

For public v1, Initialize, private Bind, Describe and DescribeNames
always report false for both `loaded` and `render_requested`. All guest
errors do too and cannot report busy true. Other successes report actual
lifecycle state. Success alone does not imply loaded. See [result kinds](PLUGIN_PROTOCOL.md#public-v1-exchanges).

**Decision**: every `Finished` carries:

| Field | Meaning |
|---|---|
| `value` | The operation's result value (tables below), or an error string. |
| `render_requested` | The instance wants `render` called again. |
| `loaded` | Whether load has completed, including any deferred result of load itself. Use false for the exceptions above. |
| `output` | Captured plugin output (what a guest prints). |
| `diagnostics` | Captured diagnostic log lines. |
| `busy` | Worker role only: a job is still settling (see [Named workers](#named-workers)). |

The host logs `output` and `diagnostics` under the plugin's source identity, even
when the call failed. Neither ever becomes frame content.

A typical host callback takes one round trip including actor entry (#608).
The host combines redraw requests across a compound delivery and publishes
the final load state to the registered web
parent generation after processing both captures. An ordinary permission update
precedes its private answers. A tick delivers pending answers before polling.

**Decision** (Q9): command, event and reply payloads are those of
[PLUGIN_PROTOCOL.md](PLUGIN_PROTOCOL.md). This document does not repeat them.
#399 defines the [public message and event schema](PLUGIN_PROTOCOL.md#public-v1-json-schema).
#400 adds typed command and reply payloads and generates the `CommandArgs`,
`EventPayloads` and `CommandReplies` tables of PLUGIN_PROTOCOL.md from it.

### Host-call authority

*Today* `PluginProcess::with_runtime(allow_host)` leaves the plugin environment
out of scope when `allow_host` is false. Even in an enabled delivery only an
acting operation makes the environment available to nested host commands.

| Operation | Host calls | Acting client | Status |
|---|---|---|---|
| `Initialize` (module evaluation) | Refused | None | **Decision** |
| `load`, `update`, `pipe`, `palette`, `web`, `render`, `tick`, `permission-result` | Allowed | The client the call names | **Decision** |
| `unload` | Allowed | The client the call names | **Decision** |
| `update` deliveries during the unload grace | Allowed | Each reply's own acting client | **Decision** |
| `cancel` | Allowed | The unload's acting client, inside the unload grace (as `yinz-async-cancel` runs today) | **Decision** |
| `retire-client` | Refused | None. It names the retired client, which is not an acting client. | **Decision** |
| `unload-status` | Refused | None (pure query) | **Decision** |
| Worker `message`, `event`, `tick`, `permission-result` | Allowed | The client the call names | **Decision** |

A refused host call returns an error `HostReply` with a diagnostic, and the call
that made it fails. In v1 worker binding happens in `Initialize` (#397).

### Wire values and routing

Call carries `actor` (null on pure operations) and `operation`. An actor
contains a numeric id and generation, either null or a canonical UUID.
The default entry invokes the live entry hook once. `restore` reselects a
saved actor. HostCall carries command and nullable permission_id. Omitted
actor denotes bare scope, null denotes detached scope. HostReply carries
`reply` as Ok with a bare payload or Err with a diagnostic. Events,
commands and replies use the typed bare codecs without recursively
interpreting opaque JSON.

The golden files contain individual message examples. For `GetPluginIds`,
pair the runner's HostCall with the host's HostReply by `exchange_id`.
Examples 4 and 6 carry a complete `PluginIds` object in `Ok`, and 5 shows
an error. The standalone runner uses `decode_typed_reply` to check each
successful reply against the command it sent.

Finished value wraps Unit, Frame(text), Unchanged, Status {finished},
Pane or Names in Ok, or contains Err with a string.
The scripted v1_runner speaks public frames using the protocol crate alone.
The separate sdk_runner exercises the same supervisor with an ordinary
Rust Plugin and the SDK's descriptor handoff. Both peers are test-only.

## Lifecycle operations

These are the operations of a parent-role runner.

| Operation | Request fields | Result `value` | Capability | Replaces | Status |
|---|---|---|---|---|---|
| `load` | configuration (string map), `initial_render` | unit | none | `Operation::Load` or `Operation::LoadWithRender` | **Decision** |
| `update` | event (PLUGIN_PROTOCOL.md event shape) | unit; settles the deferred work the event unblocks, including replies and `Timer` events (`render_requested` reports change) | none | `Operation::Update` | **Decision** |
| `pipe` | pipe message | unit; settles the deferred work the message unblocks (`render_requested` reports change) | `pipe` | `Operation::Pipe` | **Decision** |
| `palette` | palette message | unit; settles the deferred work the message unblocks (`render_requested` reports change) | `palette` | `Operation::Palette` | **Decision** |
| `web` | one authenticated web request | unit; settles the deferred work the request unblocks (`render_requested` reports change) | `web` | `Operation::Web` | **Decision** |
| `render` | rows, columns | frame text, or unchanged | `render` | `Operation::Render(rows, columns)` | **Decision** |
| `tick` | none | unit; delivers queued permission completions and settles pending deferred work (`render_requested` reports change). Sent only on the triggers in [Deferred rendering](#deferred-rendering). | none | `Operation::Tick` | **Decision** |
| `retire-client` | client | unit | none | `Operation::RetireClient` | **Decision** |
| `permission-result` | permission-request id, outcome | unit; resolves that request and settles the deferred work it unblocks (`render_requested` reports change) | none | `Operation::PermissionResult` | **Decision** |
| `unload` | none | unit | none | `Operation::Unload` | **Decision** |
| `unload-status` | none | `{finished: bool}` | none | `Operation::UnloadStatus` | **Decision** |
| `cancel` | none | unit; cancels remaining deferred work | none | `Operation::Cancel` | **Decision** |

**Decision**: `load` with `initial_render` set arms the first render for a
plugin with a pane. The host then calls `tick` even when permission prompts hold
resize events, because the tick also polls deferred work `load` started. A
headless plugin is never rendered.

**Decision**: batch delivery keeps event order. The host renders once at the end
of a batch when any result in it requested a render.

### Rust widgets in a runner

Enable `features = ["ui"]` on `yinz-plugin-sdk` for the
[native UI module and session-free example](../yinz-plugin-sdk/src/ui.rs) (#413).
Use `features = ["markdown"]` to include both UI and the CommonMark parser.
The Rust SDK uses the split types from #206. Both features use the pure
`yinz-tile` libraries without the host runtime.
See the [resolved dependency trees](../yinz-plugin-sdk/DEPENDENCIES.md).
Named workers are available with the default SDK features.

Keep a `Form` or `Dialog` in the plugin and enable `Capabilities.render`.
Subscribe to `EventType::Key` and `EventType::Mouse` during load. In update,
pass the event to `form_event` or `dialog_event` and use the resulting
`FormEvent::should_render()` for redraw. Rendering records hit rectangles.
Forward the full gesture, including holds and release. In a viewport with
at least two rows, the adapters keep space below an open `Select` or `Combo`
for at least one choice. Hover keeps the options in place. Forward the
hover and wheel events together to scroll the list without selecting a value.

Request a redraw when `set_options` or `set_suggestions` changes the list.
The adapters ignore clicks on the old list. If Enter arrives before the
refreshed choices appear, it requests a redraw with `FocusMoved` and leaves
the highlighted choice uncommitted. Press Enter again to confirm the visible
choice or Esc to dismiss it. Unchanged options still allow navigation and
confirmation in one batch.

A pressed checkbox, radio option, `Select` row or `Combo` arrow stays in
place across redraws until release. Moving focus away or resizing the
form cancels the press.
Click the visible `Combo` arrow to toggle suggestions. Moving a text or
`Combo` caret by clicking starts a new undo group for subsequent typing.
A press on blank space that closes a dropdown returns `FocusMoved` so the
next frame removes the list and updates the cursor.

A standalone editor uses `input_event` with the same prompt and one-row `Rect`
used to draw its `viewport`. It returns an `InputAction`, including `NoAction`
for missed clicks. A click that moves the caret starts a new undo group for
subsequent typing.

For independent clients, key state by the full `Host::actor()` including its
attachment generation and drop just that state in `retire_client`.

Reserve stdout for v1 protocol frames, each with a four-byte big-endian length
followed by UTF-8 JSON. Put the widget strings in the `render` result's frame
text. In the Rust SDK, use `Host::log` for plugin diagnostics. Stderr is a
separate supervisor stream. The SDK captures ordinary stdout as plugin
output, separately from the rendered frame.

- For text, tables, ribbons and lists, use `serialize_text`, `serialize_table`,
  `serialize_ribbon` and `serialize_nested_list`, or their `_with_coordinates`
  variants.
- For buttons and labels, use `Button::serialize` and `Label::serialize`. For
  forms and dialogs, use `Form::render_buffer_in_viewport` and
  `Dialog::render_buffer`. The render hook receives rows then columns.
  Pass columns then rows to the viewport. In `Plugin::render`, call
  `ui::finish_frame(host, buffer)` once on the final buffer.
  It preserves the cursor for `None` and issues
  `ShowCursor` with `null` for `Some(None)` or `[x, y]` for `Some(Some((x, y)))`.
  It checks the synchronous reply before returning the frame string.
  Handle errors without retrying. An empty frame clears the previous frame.
  A transport failure still ends the connection. For [deferred rendering](#deferred-rendering),
  use `Host::finish_frame` in the pending task's callback to supply its text.
- For prose, use `ui::markdown::render` or cache `parse` results and `wrap`
  on resize. Convert each visible line with `style_text` before serialization.
  For plain text use `ui::text::sanitize` and `wrap`. The Rust single-line
  width and truncate helpers measure whole grapheme clusters.
- For images, include `png_transmit_sequence` once per image per client, then
  `place_image_sequence` to establish the virtual placement for that client.
  Include `image_row` for each row on every render. Prefix each row with a
  cursor move when placing the image at explicit coordinates. A reconnecting
  client has a fresh image store and needs its own transmission and placement.

Rust callers migrating tile's host imports can use these paths directly.

| Previous import | Import from |
|---|---|
| `yinz_tile::agent` | `yinz_agent_runtime` or `agent_proto::agent` |
| `yinz_tile::plugin_authoring` | `yinz_plugin_authoring::authoring` |
| `yinz_tile::project_config` | `yinz_project_config` |
| `yinz_tile::prelude::ToAnyhow` | `yinz_runtime::errors::prelude::ToAnyhow` |

## Deferred rendering

**Decision**: `render` returns the latest accepted frame for that client and
size, or "unchanged" when no frame has settled. A frame that settles after the
`render` call returned sets `render_requested` on the result of the later call
that settles it: the `update` that delivers its reply or `Timer` event, or a
`pipe`, `palette`, `web`, `permission-result` or `tick`. The host then calls
`render` again for that client and size.

**Implemented (#411)** · Rust parents can override `Plugin::render_frame`.
The SDK binds a fresh pending task to the exact attachment and size, drains
callbacks and returns a same-call completion immediately. Later completion
requests redraw. A redraw from an independent callback refreshes even a
frame completed earlier in the same call. The ordinary hook's redraw still
coalesces with frame completion across shared recipients.
Resize preserves published fallbacks and cancels size-bound work.
Retirement releases all sizes for the attachment. The default `render`
hook has no frame cache.

A picker bound to `Frame::Pending` keeps its original request and acting
attachment through resize. While it is open, renders for that attachment
return the requested size's fallback or Unchanged without starting another
picker. After a resize the SDK runs the original callback once on delivery,
discards its frame text and requests a fresh render at the current size.
Save the result in plugin state for that render. To draw status at each size
while browsing, start the picker on user input independently of the frame.

**Decision**: `retire-client` releases every frame held for that client. The
host sends it when a client that rendered has no render recipient left.

**Decision** (Q4): polling is host-driven and has no periodic timer. A runner
never wakes the host, and an idle plugin receives no calls. Deferred work settles
in the call that delivers its cause (see [Call model](#call-model)). Guest
timers are host `SetTimeout` commands: when one fires, the host delivers a
`Timer` event through `update` (worker `event` for a worker), and that call
settles the timed work. The host sends `tick` to a parent only:

- once after `load`, as described under [Lifecycle operations](#lifecycle-operations);
- when the shared permission coordinator accepts a prompt answer or queues a
  permission completion for the parent generation. The `tick` delivers the
  queued completions.

*Today* these are the only two `PluginTick` senders (`plugin_process/mod.rs` `load` and
`permissions.rs` `wake_permissions`). Ticks addressed to a worker are described
under [Named workers](#named-workers).

**Open**: a periodic host `tick`, or any other trigger beyond those listed above
(including a trigger for worker-addressed ticks), and its interval. Default:
none. V1 sends `tick` only on the listed triggers. Owner: #392.

## Named workers

**Decision**: a named worker is a separate runner process started with
`Initialize` role `worker {name}`. That role binds the worker once, at start, and
replaces `yinz-worker-bind`. It has no host-call authority.

**Decision**: each worker has its own state and its own generation, distinct
from its parent's and from every sibling's. The worker generation is scoped to
the parent incarnation: parent disposal cancels and joins every worker before
the replacement starts. Replies, timers, ticks and permission completions
addressed to a worker generation reach only that worker. The host drops stale
ones.

**Decision**: the host checks an idle worker's process about every 100 ms. It checks an idle
parent only while that parent holds a [command call](PLUGINS.md#call-a-command-and-read-its-reply)
or a [key layer](PLUGIN_SDK.md#key-layers), about every 250 ms. A parent that has exited then
counts as crashed: its caller is told that it stopped, and its layers are removed. At any other
time the host notices the exit at its next operation.

**Decision**: worker names come from the manifest `workers` list for manifest
plugins (#420). Each manifest list has at most 16 distinct names of 1–128 UTF-8
bytes each. Names are unique by their exact decoded strings, so each name
addresses one worker.

For both configured runners and `exec`, each parent gets its own persistent
process per declared name. The host requests launches in manifest order.
A nonempty list requires `workers` on the parent and every child's own Ready.
Children can reach Ready in any order. A failed handshake cancels and joins
all started children before load failure. Once all have advertised support,
parent Load can proceed without waiting for worker Initialize or binding.
Workers share the parent's fixed manifest grants and permission queue, even
when the grant set is empty.

### Worker-role operations

For a tagged parent reply the executor claims after matching generation and
client, before subscription and delivery filters. Cached replay first verifies
the instance is still mapped and available. Workers claim after cancellation
checks and before attachment and permission filters. Filtered replies stay
consumed. Cleanup diverts the remaining replies in routing order.

The host sends a worker-role runner exactly these operations. *Today* they
correspond to `background_worker::Message` handling in
`yinz-plugin-host/src/plugin_process/workers.rs`.

| Operation | Request fields | Delivery | Replaces | Status |
|---|---|---|---|---|
| `Message` | name, payload; acting client of the posting call | Queued by the host; started only when the worker is not busy | `yinz-worker-message` (`Message::Job`) | **Decision** |
| `Event` | event; acting client | Only after the host's attachment-ownership and event permission checks. Claimed host replies and the worker's own `Timer` events reach it this way, as replies reach the parent through `update`. | `yinz-worker-event` (`Message::Event`) | **Decision** |
| `Tick` | none | Addressed to the worker's own generation; settles its deferred work | `Operation::Tick` (`Message::Tick`) | **Decision** |
| `PermissionResult` | permission-request id, outcome | The completion of a request this worker made, routed to it by the shared permission coordinator | `Operation::PermissionResult` (`Message::Permission`) | **Decision** |

**Decision**: a worker's timers arrive as `Event` (`Timer`) calls tagged with the
worker's generation. A `Tick` sent to the parent is never broadcast to workers.
*Today* no host path sends a worker-generation tick: the initial-load tick and
the permission wake-up carry the parent generation, and worker permission
completions arrive as `Message::Permission`, not through a tick. The host
routes a `Tick` addressed to a worker generation to that worker only, and a
worker-role runner must accept it. v1 defines no trigger for one (Open under
[Deferred rendering](#deferred-rendering)).

**Rust SDK (#412)** · Use the [compiled example](../yinz-plugin-sdk/src/lib.rs)
with a matching exec manifest. Register factories before Ready with
`Plugin::register_workers`. With a nonempty roster the SDK advertises
`workers`, `describe` and `describe-names` in every process. The parent
confirms the pane with `Plugin::pane` (defaults to the render capability)
and separately confirms all names. The manifest determines which processes
the host launches. Each child binds one factory during Initialize.

Subscribe the parent to `CustomMessage` before calling `Host::post_worker`.
The worker can answer with `Host::post_plugin` under the job's actor.
Return `Job::Complete` or bind one fresh task with `Job::Pending(id)`.
Its callback returns or the task is revoked before another message starts.
An independent wait can outlive the job. The optional `Worker::event` runs
before matched callbacks, which retain their original actors. There are no
spontaneous ticks. Worker hook and callback errors are logged on the same
turn so a rejection cannot consume the next job.

**Decision**: every worker-role result carries `busy`. After each result the
host starts the next queued `Message` only when the worker reports not busy.

**Decision**: the parent-only operations `load`, `update`, `pipe`, `palette`,
`web`, `render`, `retire-client`, `unload`, `unload-status` and `cancel` are
never sent to a worker role, and a worker-role runner need not implement them.
Update quiescence (`Message::Pause`) and `Message::Exit` stay host-internal and
send no runner operation. A retired or disposed worker is stopped without guest
unload cleanup.

**Decision**: one rejected job is logged without dropping later jobs.

*Today* a callback, frame admission or port failure stops that worker,
even if the guest already settled the job. The host reports each available
port under the source identity, display first, before logging the failure.
The worker releases its active and queued reservations on exit.

To reject a job and continue, return success with `busy: false` and put the
reason in diagnostics. After Ready, a failed Initialize, failed callback or
process exit ends that manifest worker. The host checks process status even
between calls, including while a deferred job blocks the queue. It logs the
failure and attempts one notification. The parent and siblings continue.
Posts to the stopped worker fail until reload.

An update waits for every live worker to drain before pausing the parent.
If a pending arrival disconnects, the attempt fails and resumes the gate.
Arrivals share one 60-second deadline. An earlier deferred job can delay
observation of a later disconnect. Retry skips workers that finished cleanup.

## Robustness

| Rule | Status |
|---|---|
| Each call has the advertised deadline (30 s by default). Time the host spends answering a `HostCall` extends it, as `WorkerRuntime` does today. | **Decision** |
| The host spawns every runner in its own process group (`process_group(0)`, as today). Interruption kills the whole group and reaps it. | **Decision** |
| The host keeps at most the advertised stderr bound (64 KiB by default) and drains stderr with a bounded read so a noisy runner cannot starve the deadline check. | **Decision** |
| A runner whose call failed, exceeded its deadline or was interrupted is never reused. The host disposes it, skips guest cleanup, and later work fails or starts a new incarnation under existing host rules. | **Decision** |
| A malformed frame, an oversized frame, a frame of the wrong kind or an early exit fails the call in flight. | **Decision** |

**Decision**: the runner-contract unload grace is 2 s. When it starts, the host
stops ordinary delivery and then:

1. calls `unload`;
2. calls `unload-status`; while it reports not finished, the host keeps
   delivering previously unclaimed and newly routed replies to the runner as `update` calls, in routing order,
   each with that reply's own acting client, and polls `unload-status` again;
3. calls `cancel` once `unload-status` reports finished;
4. interrupts the runner if the grace expires first.

*Today* this is the cleanup loop of `PluginProcess::dispose_with_cleanup`
(`yinz-plugin-host/src/plugin_process/mod.rs`). Delivering replies during the grace lets
an unload hook that awaits command results finish in a host-driven model. During
shutdown, background jobs stay available until plugins finish.

**Decision**: the separate 3 s `UNLOAD_GRACE` watchdog
(`yinz-plugin-host/src/plugin_bridge/lifecycle.rs`) cancels an entrypoint call
still in flight at unload or reload. It lives in runner-neutral host code and
applies to every runner. It is not part of the runner contract and a runner
cannot observe it except as interruption.

**Decision**: no hook is guaranteed after a crash or after the session shutdown
deadline. Failed or interrupted instances skip guest cleanup.

## Capabilities

**Decision**: a runner advertises capabilities in `Ready`. The initial names are
`render`, `pipe`, `palette`, `web`, `workers`, `describe` and `describe-names`.

| Capability | Enables | Host behaviour when the runner lacks it | Status |
|---|---|---|---|
| `render` | `render` calls | A plugin that declares a pane fails to load. | **Decision** |
| `pipe` | `pipe` calls | A directed pipe fails with the plugin, runner and missing capability in the diagnostic. Broadcasts skip this recipient and continue, succeeding even if every recipient is skipped. Cached pipes keep their original targeting. | **Implemented** |
| `describe` | Optional pane confirmation for manifest parents | The host uses the manifest alone. | **Implemented** |
| `describe-names` | Optional worker roster confirmation for manifest parents | The host uses the manifest worker list alone. | **Implemented** |
| `palette` | `palette` calls | The host never sends `palette`; the plugin offers no palette entries. | **Decision** |
| `web` | `web` calls | The host never sends `web`; the plugin offers no web routes. | **Decision** |
| `workers` | the `worker {name}` role | A plugin that declares workers fails to load. | **Implemented** |

**Decision**: a load failure for a missing capability carries a diagnostic that
names the plugin, the runner and the capability.

**Decision**: mandatory operations depend on the `Initialize` role. A
parent-role runner must support `load`, `update`, `tick`, `retire-client`,
`permission-result`, `unload`, `unload-status` and `cancel`. A worker-role
runner must support only `message`, `event`, `tick` and `permission-result`. A
runner that advertises `workers` supports both roles.

## Runners

**Decision**: runner kinds are:

| Kind | Process | Status |
|---|---|---|
| `exec` | Built in: the manifest `command` is the runner process. | **Decision** |
| configured | Declared by name in a top-level `plugin_runners { ... }` block in config.kdl (Q10). Each entry names a command and its arguments. | **Decision** |

Declare one named child per command in `config.kdl` or a drop-in.
Or add it with **Configuration…** in the command palette, under **Plugins** and **Plugin runners**.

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

Names are case-sensitive. Use one block per layer and unique, nonempty names.
`steel` and `exec` are reserved. Supply a nonempty string program other than
`.` or `..`, then literal string arguments. Empty and spaced arguments keep
their boundaries. The optional single `env` block takes unique nonempty names
without `=`, each with one string value. An empty value is valid. NUL,
annotations, properties and other children are invalid.

When upgrading, remove or rename any `steel` key in the global block before
editing manifests. Replace the script with a v1 program and select `exec`,
or port it to a trusted configured runner and set its entrypoint.

Defaults define no custom runners. The main file, site and user `config.d`
files (sorted within each directory), then layout settings layer by name.
A later definition replaces the entire command including its environment.
A broken drop-in is skipped as a unit. Managed saves preserve sibling names.
Remove a definition from its file to reveal any lower definition on reload.
Invalid composition leaves both the live session and the file unchanged.
If valid live settings cannot be saved due to I/O, they remain unsaved.
Deferred and save-only changes apply only after successful persistence.

Each load captures the session table on the plugin thread before queuing
work. A committed replacement reaches subsequent loads even if its author
disconnects. Queued loads, their workers and running instances keep their
selection. Repeated notifications from a permanent editor save preserve
runtime overrides unless the resolved disk table changes. Explicit plugin
reload creates a new instance. Registration alone starts nothing. Manifest
reload reads the declarations again and selects from the current registry.

Offline `yinz plugins check` validates declarations without running a build or
runner. With `--handshake`, a launch-ready plugin uses public v1 through parent
Initialize and actorless Describe under one startup deadline. The check compares
the effective pane and required render and workers capabilities. Worker names
come from the manifest. Unsupported discovery fails this optional check.
The runner stops before Load. See [Manage a plugin](PLUGINS.md#manage-a-plugin).

Ordinary runners use the supplied absolute plugin root. A program with a
slash is absolute or relative to that root. Bare names search the child's
effective PATH in order. Relative and empty components start at the root.
An unset PATH defaults to `/usr/bin:/bin`. Permission denial takes precedence
over later misses. A format error stops the search. There is no shell,
expansion or script fallback. The literal program remains argv[0].
Only a configured runner gets the resolved absolute entry appended once,
also sent in Initialize. The transport adds no arguments.

Spawn contract:

| Item | Rule | Status |
|---|---|---|
| argv | configured runner: its command and arguments, followed by the plugin entry path. `exec`: the manifest command and its arguments. | **Decision** |
| environment | The server's environment, inherited without clearing, for every kind. | **Decision** |
| Yinz-specific variables | Ordinary runners receive `YINZ_PLUGIN_ID` and `YINZ_PLUGIN_RUNNER`. | **Decision** |
| working directory | `exec` and configured runners use the selected manifest directory, also the base for relative manifest paths. | **Decision** |
| stdio | stdin and stdout carry frames; stderr carries diagnostics. | **Decision** |
| descriptors | For `exec` and configured runners the host closes every inherited descriptor above 2 at spawn. | **Decision** |

The configured environment overlays the server environment. The host then
sets `YINZ_PLUGIN_ID` to the decimal Initialize plugin ID shared by parent
and workers and `YINZ_PLUGIN_RUNNER` to the selected key, including `exec`.
These values correlate startup logs. Initialize supplies authoritative
identity, generation and role. Neither the environment nor Ready grants
authority. Session and pane environment settings are separate.

Each process has a private group and piped streams. Both Unix transports
retire the ordinary group before reaping the leader. The 30-second Hello
and Ready deadline starts after spawn. Calls have 30 seconds plus host
callback time. Frames are limited to 96 MiB. Stderr retains the first
64 KiB and marks overflow. Failed or interrupted handles cannot be reused.
The bridge allows three seconds before interruption and a separate two
seconds for cleanup.

Startup errors identify the selected key and exact command. For example,
a missing `exec` program reports `runner "exec" command ["missing"] failed to
spawn (ENOENT, …), stderr=<unavailable>`. A nonexecutable file reports
`runner "exec" command ["./tool"] failed to spawn (EACCES, …), stderr=<unavailable>`.
An early exit can report `runner "python" command ["python3", "/p/main.py"]
exited before Ready (…stdout EOF…), stderr="import failed"`. A silent
exit has `stderr=<empty>`. Negotiation diagnostics include the host offer
and readable peer software and version fields, otherwise unknown.

**Decision** (Q8): for `exec` and configured runners the host closes inherited
descriptors at spawn and applies no memory limit. Descriptor closing is a
robustness rule (no server socket or file outlives its purpose in a child). This
document plans no sandboxing, trust tiers or confinement for manifest runners.

## Manifest

**Implemented (#406)** · The host prepares one manifest per load and shares
it across the initial clients. It applies `pane` to the load configuration
before scheduling initialization. A pane requires `render` and receives
`initial_render: true`. Headless instances never render, including when
`unless` matches. The host sends JSON null for the opaque runner payload.

A manifest parent may advertise `describe` in Ready. After Initialize and
before Load, the host then sends one actorless Describe with the same
configuration. Return a boolean in `Value::Pane`. Any disagreement with the
effective declaration, malformed result or host call fails startup. Omit the
capability to rely on the manifest alone.

Independently, a parent may advertise `describe-names`. After any pane
confirmation and render capability check, the host sends one actorless
`DescribeNames` without arguments, before starting children. Return
`Value::Names` with a JSON array such as `["refresh", "index"]`. It must
match the entire manifest roster, including an empty list, in any order.
Invalid names, duplicates, missing or extra names and host calls fail startup.
Omitting this capability leaves the manifest list unchanged. Each discovery
call has its own 30-second deadline and capture limits.

Yinz runs an optional `build` before checking the launch target for both
exec and configured runners. Without it, supply the file or a PATH program.
Provider discovery is separate (#407).

| Field | Meaning | Status |
|---|---|---|
| `runner` | One nonempty string, either `"exec"` or a configured runner name. Names are case-sensitive. `"steel"` is reserved. | **Decision** |
| `entrypoint` / `command` | Exactly one. Configured runners use `entrypoint "<relative file path>"` relative to the selected manifest directory, within the applicable containment root. `exec` uses `command "<program>" "<arg>"...`. | **Decision** |
| `pane` | Omit for a headless plugin. Use bare `pane` to always declare a pane, or `pane unless="<key>" value="<value>"` to declare it unless the load configuration maps the key to that exact value. The properties may appear in either order. | **Decision** |
| `workers` | An optional list of at most 16 string names of 1–128 UTF-8 bytes each, unique by exact decoded name. See [Named workers](#named-workers). | **Decision** |
| `permissions` | An optional list of canonical `PermissionType` names such as `"ReadFiles"` and `"PluginData"`. See [Permissions](#permissions). | **Decision** |
| `agent-provider` | Optional `agent-provider "<relative file path>"` naming a JSON file (Q6, #407). | **Decision** |
| `build` | Optional `build "<program>" "<arg>"...` to run before start and reload. | **Decision** |
| `name` / `version` | Optional metadata, one string per node. | **Decision** |

**Decision**: the manifest is flat. Live declarations may appear in any order.
Each field may appear once. The validator rejects unknown nodes, child blocks,
type annotations and properties outside the conditional pane form. Omitted and
bare `workers` and `permissions` produce empty lists.

**Decision**: the selected manifest directory is the working directory and
relative path base for manifest plugins, including path-based build programs.
It also supplies the containment boundary for local plugin declarations. Git
declarations use the pinned repository root as their containment boundary.
For `tools/plugin.kdl` in a pinned Git checkout, `./plugin.py` starts in `tools`
and `../shared/plugin.py` can resolve into a sibling directory inside the same
pinned repository.

**Decision**: relative file declarations use Unix slashes and retain their
decoded spelling, including interior dot and parent components, repeated
separators and literal backslashes. A path must be nonempty, contain no NUL,
and have neither a leading nor trailing slash nor a final `.` or `..` component.
A slashless program in `command` or `build` names a program to look up. A program
containing a slash is a relative file declaration. Programs must be nonempty
and differ from `.` and `..`. All argv tokens must be NUL-free. Arguments keep
their order and spelling, including empty strings and strings containing spaces.

Location resolution (**Decision**): a manifest is selected only when the
location names it explicitly. There is no automatic discovery.

- `file:` — a location naming a file called `plugin.kdl`, or a directory
  containing plugin.kdl, selects that manifest.
- Git — the alias or descriptor `entrypoint` selects a relative path whose final
  component is `plugin.kdl` inside the pinned repository root, for example
  `entrypoint "plugin.kdl"` or `entrypoint "tools/plugin.kdl"`. This selector
  chooses the manifest. The manifest's own `entrypoint` names the file to launch.
- Git aliases must explicitly select the manifest. Omitted entrypoints are refused.

On Linux and macOS, call
`yinz_config::plugin_manifest::read_manifest(selected, pinned_root)` with
`None` for local selections or `Some(repo)` for pinned Git selections.
Both arguments are native paths relative to the caller's working directory
unless absolute. For example, pass `checkout/tools/plugin.kdl` and
`checkout` separately. The reader neither joins them nor discovers a filename.

The reader holds the manifest parent and any Git root (#734), opens the
exact final name without following a link, and reads up to 65,536 bytes of
UTF-8 KDL from a regular file (#733). It checks the launch, build and
provider declarations against those same directories, then confirms
directory identities, physical spellings and containment again. A declared
build can explain a missing launch file provisionally. Path-based build
programs and provider files must already exist.

The returned `ManifestFile` contains the original typed declarations in
`manifest`, the exact `selected` and `pinned_root` inputs and the physical
`manifest_dir` and `containment_root`. These are point-in-time observations.
A physical spelling may be inaccessible from the filesystem root. The
reader retains no handles, runs no build and loads no plugin. Revalidate
launch paths after building and before launch.

#403 provides the engine-free `yinz_config::plugin_manifest::validate_manifest`
API. It borrows the caller's parsed KDL document and returns owned typed
declarations, including validated permission names, or a structured error with
the supplied source path, decoded field, expected form and an AST byte span
when available. The caller retains the AST. Workspace checks cover the
validator crate's declared dependencies and its resolved engine-free graph.

For a constructed document, a node annotation or child block on a launch
declaration highlights the whole node when its span is available. The error
names the offending field. If the first `runner` declaration is valid, its
value determines the expected launch form even when it comes later.
For example, an annotated `entrypoint` paired with `runner "exec"`
shows the expected `command` form. A missing or invalid first runner leaves
the field's own form in place. Duplicate declarations take precedence over
shape errors on the duplicate.

#457 provides private KDL 4.5.0 identifier and value parsers. Both take the
original UTF-8 source and an absolute byte cursor. They return decoded scalars
with half-open original byte ranges or diagnostics at original byte positions.
The shared source limit is 65,536 bytes inclusive.

#496 provides the engine-free `yinz_config::plugin_manifest::parse_manifest` API.
It takes the caller's source path and UTF-8 text and returns an owned typed
manifest. `ManifestTextError::Syntax` identifies syntax and budget failures in
the original text, including trivia and disabled syntax. It carries the caller's
path, the decoded declaration name when available, the expected form, a byte
range and a one-based line and Unicode scalar column. `ManifestTextError::Validation`
carries the borrowed validator's diagnostic for the assembled live declarations.

After adding Yinz error context, use `{:#}` or `{:?}` to see the context and
the complete diagnostic together. Downcast to `ManifestTextError` and call
`diagnostic()` for the structured fields. For a selected file, downcast to
`ManifestFileError` and call `text_error()` to borrow the parse or validation
error, if present. The source chain skips these already displayed diagnostics
and private reader wrappers. File failures expose their underlying native
cause directly when available. Context can therefore include the bare OS or
UTF-8 detail again, with the selected path and operation shown just once.

The parser checks the inclusive 65,536-byte limit before framing. It allows up
to 16 pending slashdash targets across document and entry framing and up to
16 open block comments independently. It rejects child blocks and node and
value type annotations even in disabled syntax. These syntax errors point
at the opening `{` or `(` and use the field's own form before runner pairing.
A bare line comment ends a node. A backslash continuation can carry a
pending target onto the next line.

For every live or disabled entry, first probe the identifier. An identifier
error takes precedence over looking for equals. On a match with immediate `=`,
commit to the property value at the very next byte and check for annotations there.
On a recoverable miss or a match without immediate `=`, try a positional
value at the original cursor. A declaration name requires a match. Resume
framing at the exact exclusive leaf endpoint and interpret the suffix there,
including surplus raw closing hashes, separators, comments, newlines and
continuations. A completed disabled entry supplies separation for one
following entry. Assemble the live AST with original source spans and pass it
to #403's validator.

For a quoted `command` argument, an identifier error can indicate a missing
closing double quote or an unsupported escape. Close `"okay` as `"okay"`.
To pass a literal backslash in `bad\q`, write `"bad\\q"` or use `r"bad\q"`.

The #457 plan v9 assignment packet (`4a60bbff-34cc-4eed-9984-cadded9765f4`)
retains the whole-manifest fixtures for #496 in the `manifest-tests` step at
`planningContext.history[4].plan.steps` (v5). The original responses, including
unresolved framing, diagnostic and AST-span obligations, remain at
`planningContext.history[5].plan.revision.responses` (v6). This includes the
completed and pending slashdash cases at bare and escaped line comments and the
public committed numeric errors and overflow controls. The signed radix and
unterminated quote responses are at `planningContext.history[6].plan.revision.responses`
(v7), and the escape-boundary, trivia-isolation and historical-reference
responses are at `planningContext.history[7].plan.revision.responses` (v8).
The v9 `framing-and-budgets` step adds the public suffix and malformed quoted
identifier regressions.

#507 provides native discovery on Linux and macOS. With #525,
`yinz_config::plugin_manifest::discover_manifest_path` takes a borrowed
`ManifestPathDeclaration` and the caller's held manifest-parent directory.
The `command`, `build`, `entrypoint` and `agent_provider` constructors retain
the exact field, caller-supplied source label and decoded spelling. Command and
build declarations also borrow argv. Both success and typed admission errors
retain the declaration, whose lifetime is independent of the base descriptor.

Validation and discovery check the inclusive 65,536-byte decoded declaration
limit before scanning or copying a path or program spelling. This limit also
applies to constructed KDL documents and direct typed declarations. The parser's
separate, inclusive 65,536-byte budget covers the entire UTF-8 source text.
Admission distinguishes excessive size, embedded NUL, malformed spellings and
program spellings that conflict with their declared lookup or relative-path
variant. A declaration refusal returns `Err(ManifestPathAdmissionError)`.
An admitted declaration returns `Ok(ManifestPathDiscovery)`, whose `outcome`
contains the result of any native calls. Lookup-only programs return without
checking the filesystem or PATH. An admitted relative path first goes unchanged
to a followed metadata lookup against the held directory, subject to native
limits. Its native error or nonregular selection takes precedence over
component discovery. Display includes the native error message for an initial
lookup failure and the applicable spelling rule for a malformed declaration.

After a regular selection, discovery records the ordered native forward and
explicit parent transitions, using unchanged component bytes. Each named
observation, including a named auxiliary failure, carries a half-open range in
the original decoded UTF-8 declaration. Discovery compares one-name directory
metadata with the reached handle. It returns a matching
regular terminal observation or hands off an intermediate or terminal link with
the prefix steps, link role, observed type and identity, and live parent. The
result borrows the caller's exact descriptor when there is no transition and
owns the reached descriptor after a transition. Auxiliary failures retain the
original regular type, device and inode alongside the later error or conflicting
observation.

#522 adds `yinz_config::plugin_manifest::validate_manifest_path` on Linux and
macOS. Pass the declaration, the held selected manifest directory and the held
containment root, in that order. For local plugins pass the same descriptor
twice. For Git plugins keep the selected directory as the lookup base and pass
the separately pinned repository root last. The validator shares discovery's
admission, lookup bypass and original selection. An admitted
`ManifestPathValidation` retains the declaration and any successful initial
selection. No validation handle escapes, and the validator never reads file
content.

#517 resolves ordinary intermediate and terminal links after a regular
selection. Discovery still stops at the first link. Validation records a
`ManifestPathStep::Link` at each occurrence with its role, actual parent,
no-follow binding, raw target and, for absolute targets, the held identity
of `/`. A component's `origin()` identifies the declaration or the supplying
link's zero-based step index. Its `range()` indexes bytes in that source.
`source_target()` retains the native bytes even on a diagnostic, and
`declaration_range()` gives the outer declaration component. Targets need
not be UTF-8.

The walk reads a single name with `readlinkat` from its live parent and
checks the binding again. A full 256-byte buffer requires a fresh read at
twice the capacity, repeated until the result fits with room to spare.
Every retry must match the entire preceding prefix. A repeat of a link in
one parent must agree on both binding and complete text. The walk pauses
the remaining suffix while traversing each target in native order. Relative
links start at their parent. Absolute targets restart at a fresh search
handle for `/`. Separators, dots and parent hops retain their directory
requirements through each resumption. The validator never passes a flattened
expansion to the kernel or uses procfs to reconstruct a path.

On Linux the first link in **each** original walk requires one independent
`openat2` from the borrowed manifest directory on the untouched declaration.
It uses `O_PATH | O_CLOEXEC`, zero mode and only `RESOLVE_NO_MAGICLINKS`.
For a positive selection, a held empty-name `statx` must corroborate the regular tuple
before expansion. The handle is released immediately. Unavailability of
either operation yields `Insufficient` with the original field, operation
and cause. There is no ordinary retry for this required open. The optional
rooted directory opens described below have their own retry policy. On
macOS the original followed lookup and the named and held observations
below supply the native evidence.

#518 requires platform attachment evidence during discovery, initial
validation and closing. A known nonregular initial type still takes
precedence. A successful lookup with unknown type or incomplete proof
returns `Insufficient`. The caller can inspect the returned fields, including
a partial initial selection, the operation and the exact declaration.
A disagreement between comparable values produces a discovery disagreement
or a validation `Contradiction`.

* Linux uses descriptor-relative `statx` for the unchanged followed spelling,
  individual no-follow names (including recovery entries) and held directories
  with `AT_EMPTY_PATH`. Each result needs type, inode, device and a mount ID.
  The returned mask determines which fields are present. Unique IDs take
  precedence when granted. Ordinary IDs suffice when both observations
  supply them. Different kinds are incomparable even if their numbers
  coincide. Missing fields and incomparable kinds have separate reasons.
* Only `ENOSYS` on the whole Linux request triggers one followed `fstatat`
  on the same descriptor and unchanged spelling. Its own error is the
  original lookup error. Regular success preserves the selected object with
  auxiliary `statx` errno and insufficient attachment evidence. Closing
  retains the initial selection alongside the new observation. Errors at
  named and held requests stay auxiliary at that operation.
* macOS uses followed and no-follow `fstatat` for names and `fstat` followed
  by `fstatfs` on each held directory. Name-to-handle comparisons use the
  common object fields. Observations of the same held directory also need
  both native `f_fsid` words to agree. A missing identity after success
  differs from a failed `fstatfs`, which retains the successful object and
  raw errno at that site. A terminal never inherits its parent's identity.

For a regular file, the validator records each forward name and native `..`
in order, even when a later step retraces it. It checks parent relations as
soon as their predecessors are known. During the initial walk, each successful
repeat of an exact name in the same held parent or of `..` from the same held
child costs one comparison against the first observation. A different type,
device or inode yields `Contradiction` immediately, even on a discarded
detour. On agreement, the validator keeps every position and continues with
the usual opens and held checks.

The last actual arrival at the root since the final absolute restart (or
since the base if none) determines the suffix to walk from it. Link names
and cancelled edges do not appear in the downward route. The original
chronology retains every detour. An absolute restart without a subsequent
root visit requires a fresh search handle for `/` and its self-parent hop.
A departure through the containment root's parent after the last arrival
can establish `Outside`. When there is no absolute restart or root visit,
a search-only ascent from the selected directory checks every overlapping
parent observation before deciding where to stop. A native self-parent reached short of the root establishes a
separate `Outside` witness. Only an ascent that reaches the root needs
directory enumeration. A second ascent
checks the same relations and recovers exact native names one component at
a time. Each entry is checked against every matching original binding in
that parent and each directory against every recorded parent hop from it
before filtering for the sought child. Each overlapping position costs a
separate comparison during the original walk, ascent and name recovery.
A matching entry stat reserves its first comparison even if the stat fails.
An unrelated entry that disappeared can be skipped while a match remains
possible.

With links, both forms of `Outside` require a closing pass. It repeats the
untouched selection, qualification where applicable, original names, link
bindings and bytes, exact terminal parent and name, and held root. It also
rechecks the departure or every ascent hop through the same self-parent.
Link-free outside results still finish in the initial pass.

`Confirmed` requires independent traversal from the held root and a closing
repeat of the unchanged original selection, original walk, recovered prefix,
rooted endpoint and their joins. The proof retains names, metadata and
positions without live descriptors. A conflicting observation or loss of a
relied-on name yields `Contradiction`. Unavailable evidence, including denied
enumeration or end of stream without a match, yields `Insufficient`. Native
errors on the whole operand remain `OriginalError` even during closing.
Diagnostics identify the stage, side, operation, available tuples, native
errno when present and the original byte range or recovered position.

Only forward directory opens from the pinned root during rooted traversal
try optional scoping. Linux uses `openat2` with `RESOLVE_BENEATH` and
`RESOLVE_NO_SYMLINKS`. macOS adds `O_NOFOLLOW_ANY` to `openat`. An unsupported
attempt (`ENOSYS`, `EOPNOTSUPP` or `EINVAL` for these fixed flags, plus
`ENOTSUP` on macOS) retries once with ordinary no-follow search flags on
the same parent and name. On Darwin, `ENOTSUP` (45) and `EOPNOTSUPP` (102)
are distinct. Required `fstatfs` failure with errno 45 stops the proof.
Both open paths require fresh held corroboration. The proof or refusal
retains scoped attempts by stage, route and position, including each
original errno independently of subsequent failures.

The proof uses at most three additional descriptors in total, including
transient qualification owners. Discovery uses at most two. Validation has one
65,536-unit allowance independent of admission. Native attempts, including
supplemental queries, retries, stream adoption and each directory read,
and positional comparisons consume work. Each possible acquisition reserves
its release before dispatch. A link read prepays one attempt plus one unit
per started 64 bytes of capacity. Target scans, copies and comparisons
also pay by 64-byte blocks. Target components including dots, span pushes,
resumptions and replay share the same allowance across both passes.
Exhaustion yields `Insufficient` unless a whole-operand error has already
been observed. Confirmation describes the observations
at validation time. Launch re-resolves the path under #406.

These observations describe what each native operation saw at that instant.
The held manifest directory supplies the lookup base, which can be inside a
separately pinned Git containment root. Display and Debug clip each diagnostic
or view excerpt to 256 original bytes before escaping, including the parser's
expected form. Each rendered diagnostic or view stays within 5 KiB, including
alternate Debug. Parser Display keeps its unquoted prefix for short printable
source and field values and reports the original byte offset. Debug quotes
short text and preserves printable Unicode, including visible marks after a
printable character. Keycaps on digits, `#` and `*` stay readable with or
without the emoji presentation selector. A standalone selector is escaped.
Controls, invalid bytes and clipped excerpts are escaped. A decoded newline
in an unknown field appears as `\n` on one line. The structured field retains
the newline and the span covers the original node spelling.
Successful views omit argv and the component chronology from formatting, and
the original declarations and observations remain available through the API.

#### Missing names and dangling links

By default a failed whole lookup keeps its native cause in `OriginalError`. For
`ENOENT`, #590 adds separate evidence in `ManifestPathValidation::absence`.
Discovery still returns the original failure immediately. Validation starts
from the borrowed manifest directory and walks the unchanged declaration
to the first missing no-follow name. It checks that single name twice in
the same held parent, repeats the followed whole lookup, then repeats the
walk from the base. Every one of these absence observations must return
`ENOENT`. The repeat must match the ordered bindings, held identities,
parent hops, link text, restarts and exact component bytes and ranges.

On Linux, before expanding the first link in each walk, the required
no-magic `openat2` on the original operand must also return `ENOENT`.
Unexpected success releases the descriptor immediately and stops the
diagnosis. Only a followed whole lookup can fall back from `statx` to
`fstatat` on `ENOSYS`. Each pass retains its own native and auxiliary errno.

* `Missing` identifies a declaration name. For example, if `dir` points
  to an existing `folder`, the missing name in `./dir/missing` belongs
  to the declaration after the target resolves.
* `Dangling` identifies the link step whose target supplied the missing
  name. For `./dangling` pointing to `missing`, the component range
  indexes the target bytes. Resuming an outer target after another link
  attributes the missing name to that outer link.
* `Uncertain(Stopped(...))` records the separate diagnostic site and cause
  for a disagreement, lost binding, missing evidence or exhausted work.
  The named operation gives the component role and `absence_check`
  distinguishes the candidate, replay candidate and recheck.
  `Uncertain(ClosingSelectionLost)` means the original selection succeeded
  before closing returned `ENOENT`. The selection and prior scoped attempts
  remain available. No new absence walk starts in this case.

Both corroborated outcomes retain descriptor-free initial and closing routes
and the repeated whole observation. All work uses the same allowance and
descriptor limit. A `Missing` observation alone can describe a path outside
the root. Only the additional checks below qualify a build output.

#### Provisional launch paths before build

Use `ManifestPathDeclaration::pre_build_launch(source, &manifest)` with
`validate_manifest_path(declaration, manifest_parent, containment_root)`.
The lookup starts in the held manifest directory. Supply that descriptor
again for local containment, or the independently held repository root for
Git. Only the same manifest's declared build enables this exception for a
path-based exec command or a configured runner's entrypoint. A slashless
command remains a lookup. The ordinary constructors, build program and
agent provider still require existing files for path operands. Discovery
and admission are unchanged.

Only an initial native whole-path `ENOENT` can yield `BuildOutput`. This
provisional outcome retains the original error and a descriptor-free
`ManifestBuildProof`. The declaration retains the source, spelling and
argv. The two original walks and their exact gap positions remain in
`absence`. No file was selected. This proves neither writability nor
permission to create, open or execute anything. Use the same declaration's
`existing_only()` for fresh strict validation after the build and again
before launch, even if the first validation returned `Confirmed`.

* Each pass checks the base, root and deepest directory using held identity,
  attachment and an independent `fstat` of the same object with a positive
  link count. Counts can change. The last actual root arrival, native parent
  hops, absolute restarts, search ascent and name recovery follow the regular
  proof. Both passes check the recovered prefix even if a parent hop cancels
  an edge. From the held root each pass must reach the same live parent and
  observe the same raw name absent twice. A link-supplied gap stays
  `Dangling`. A witnessed departure or self-parent short of the root must
  also survive closing.
* The original and rooted cursors each query `fpathconf(_PC_NAME_MAX)` in
  both passes. All four results must agree on a positive byte limit. A
  return of -1 with cleared errno means indeterminate. A failed query retains
  its errno. Neither permits guessing a limit. Assume ordinary descendants
  on this filesystem and check the first missing name and every remaining
  name, including the last, against the inclusive limit. Preserve repeated
  separators and dots. A later `..` cannot be resolved through an absent
  directory. Continue checking for excessive lengths and otherwise refuse at
  that hop. The original native lookup determines whole-path length errors.
  No flattened or absolute spelling is required.
* On refusal the primary `OriginalError` retains the actual whole-lookup
  cause. Inspect `absence` and `build_refusal` for the stopping operation,
  contradiction, insufficient evidence, outside witness or suffix problem.
  A hidden excessive name reports its byte span, length and limit without
  a synthetic errno. An outside witness takes precedence over suffix limits.
  Native `ENOTDIR`, `EACCES`, `ELOOP` and `ENAMETOOLONG` remain native errors.

During recovery, a listing of the exact gap in its corroborated parent is
incompatible with the negative proof. A positive no-follow stat records
unexpected presence and the observed metadata. Even a following `ENOENT`
stops immediately with `ListedThenMissing` at `Recovery/EntryNamedStat`.
The diagnostic keeps that errno and the original gap position separately
from the initial whole miss and the child being recovered. A vanished
unrelated sibling can still be skipped. Listings never establish absence.

All passes share the 65,536 units described above. Each read costs one unit.
EOF and read failure have no record cost. For a returned name of n bytes,
including dot entries, scanning and copying each cost `ceil((n+1)/64)`
units including the terminator. The scan pays before each block and stops
at the first NUL within the record. Matching and diagnostic storage reserve
four units per started 64 name bytes before filtering. Each recovered
spelling copy is charged separately. A stat overlapping an original
binding or the gap must reserve two units together for the call and first
comparison, even on failure. With one left neither runs. Further overlaps
pay individually. The negative walk also pays for declaration processing,
components, held queries, limit comparisons and the suffix scan. Recovery
drops the listing stream before opening the matched child. The same three
extra descriptors suffice through closing. Public validation still refuses
opaque aliases, including Linux procfs descriptor aliases. Ordinary paths
and ordinary symlinks use the public validator. The private Linux check
below applies only to optional alias work (#510 and #732) and cannot
authorize a launch or a build.

#### Native attachment checks

Run the ordinary path tests and downstream consumer on both platforms.
They exercise measured insufficient evidence when the minimum is unavailable.

```sh
cargo x test -- -p yinz-config --lib -E 'test(/^plugin_manifest::path_tests::/)' --no-tests fail
cargo x test -- -p yinz-session --lib -E 'test(/discover_manifest_path_public_api$/)' --no-tests fail
```

The `ordinary_link_` tests cover native ordering, exact hard-link names,
retry boundaries, detached conflicts, work cutoffs and descriptor release.
Set `YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1` to require the applicable native
capabilities and effective permissions. Run the ignored Linux tests separately
with mount evidence, working `openat2` and Bubblewrap for the procfs check.

```sh
cargo x test -- -p yinz-config --lib --run-ignored only -E 'test(/^plugin_manifest::path_tests::strict_linux_ordinary_links$/)' --no-tests fail --no-capture
cargo x test -- -p yinz-config --lib --run-ignored only -E 'test(/^plugin_manifest::path_tests::strict_linux_links_without_proc$/)' --no-tests fail --no-capture
```

Run each portable absence case separately on Linux and macOS with the
fixture guard. The Linux-only cases exercise qualification, fallback and
the public work limit. The strict ordinary link checks also require both
negative controls, including inside the Linux procfs mask.

```sh
(
    set -- dangling missing_suffix routes replay_presence closing_loss conflicts cutoffs views
    if [ "$(uname -s)" = Linux ]; then
        set -- "$@" linux_unavailable linux_unexpected_owner linux_repeat_fallback linux_limit
    fi
    for case_name do
        env YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 cargo x test -- -p yinz-config --lib \
            -E "test(/^plugin_manifest::path_tests::ordinary_absence_${case_name}$/)" \
            --no-tests fail --no-capture || exit "$?"
    done
)
```

The independent Linux attachment check also requires mount evidence.

```sh
cargo x test -- -p yinz-config --lib --run-ignored only -E 'test(/^plugin_manifest::path_tests::strict_linux_attachment$/)' --no-tests fail --no-capture
```

For #418 run this ordinary public reader compatibility check separately
on Linux and native macOS/APFS. Record the exact SHA, OS, fixture mount
and all three successes. Repeat after integration if reader, validator or
fixtures change. Native macOS/APFS remains open until measured there.

```sh
env YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 cargo x test -- -p yinz-config --lib -E 'test(=plugin_manifest::file_tests::documented_public_reader_paths)' --no-tests fail --no-capture --retries 0
```

The controller records #518's earlier Linux gate at
`adfff3b1aa670baee8c67492731d8d1c1492fb9f` (receipt
`43d18825-3f2f-4ae7-96eb-e462bcf57e99`) including `native_attachment_controls`.
That supports the earlier attachment work only. The broader independent
link, attachment and scoped fallback audit below remains separate from
#418. Record its exact tested commit and host too.

```sh
cargo x test -- -p yinz-config --lib --run-ignored only -E 'test(/^plugin_manifest::path_tests::strict_darwin_ordinary_links$/)' --no-tests fail --no-capture
cargo x test -- -p yinz-config --lib --run-ignored only -E 'test(/^plugin_manifest::path_tests::strict_darwin_apfs_attachment$/)' --no-tests fail --no-capture
cargo x test -- -p yinz-config --lib -E 'test(/^plugin_manifest::path_tests::darwin_scoped_enotsup$/)' --no-tests fail --no-capture
```

For each host record the filesystem, required observations, optional scoped
results, fallback errnos and completion through closing for the local
`./target/release/my-plugin`, Git sibling `../shared/plugin.py` and nested
`plugin.py`. The last case must recover `tools` and replay both rooted walks.
The dispatch guard checks the verifier's operands and descriptor provenance.
It does not disable procfs for process startup or the host. Report native
dual requests separately from ordinary-only test requests, forced failures,
synthetic changes and unavailable capabilities. A strict pass requires
the minimum on all three paths. Record any unavailable optional native
branch for follow-up on a capable host.

#### Linux manifest-path evidence roster

Choose the profile before reading the report. The ordinary child runs
only the two stationary #603 cases below. The guard changes how to handle
a missing prerequisite. It never changes the roster. A private two-row
control checks the same accounting with inert values.

**Private Linux directory proof (#731).** This separate profile checks a
stationary directory jump followed by named directory steps and one exact
regular, directory or missing terminal. Each pass starts with a followed
lookup of the unchanged declaration at the borrowed manifest parent.
It checks ordinary provider links component by component, including
cancelled steps. A no-magic probe returning `ELOOP` requires independent
selection of the prefix and of the link from its held parent. The proof
never expands the opaque link's text.

The proof ascends from the selected directory before listing anything.
Once it reaches the separately held root, it ascends again to recover names
and checks those names by descending from the root without following links.
The exact suffix and endpoint must agree. A miss needs two no-follow
`ENOENT` observations in the same live directory on each walk. All discovery
owners are released before Closing repeats selection, ascent, enumeration
and descent. Initial evidence can veto Closing observations. It supplies
no Closing operands. Both passes share 65,536 work units and at most three
additional descriptors, including qualification and adopted streams.

Run the two ignored selectors below separately. The directory child needs
an owned writable worktree target, a non-root user, working procfs,
comparable statx mount IDs, openat2 and effective permission changes.
`YINZ_TEST_TMPDIR` selects the fixture parent through xtask. Check the actual
fixture device, mount and filesystem magic against the worktree target.
The allocation cap is the smaller of 64 and the inherited soft limit.
Require eleven simultaneous free slots after fixture holds. The caller
inventory includes slots above the cap and checks both descriptor and
file status flags.

Require one `Directory` preflight, six `DirectoryCase` lines in this order
with source `Native` and status `Complete`, then the final `Restored` line.
Each case has its own private tree with root `repo`, manifest directory
`repo/base` and link `via` to `/proc/thread-self/fd`. The decimal component
`n` names a held directory, normally `repo/team`.

| Case | Required observations |
|---|---|
| N-provider | Check absolute, provider-relative and declared forms of the alias and child. Scoped search of `team` succeeds. Scoped `n/.` and no-magic `./via/n` both return `ELOOP`. The regular terminal is `alias`. |
| N-dir-existing | Resolve `detour/../detour/../via/n/loop/../existing` through both visits, the suffix reversal and the held directory terminal. |
| N-dir-missing | Require two whole misses and four candidate/recheck pairs for `missing`. |
| N-outside | Hold a sibling of `repo`. Require the independently measured chain to a self-parent short of the root, followed only by cleanup. |
| N-restricted-success | Change the held directory from 0700 to 0100. Read-open fails, search and lookup of `allowed` succeed through Closing. |
| N-restricted-unavailable | Change 0700 to 0400. Read-open succeeds, search fails and the first whole lookup of `denied` returns `EACCES`. |

Both permission cases check the held directory, accessible sibling,
effective read and search, and direct and aliased lookup before restriction,
under restriction and after restoration. An expected refusal requires its
full evidence. Missing prerequisites, partial traces or cleanup failures
leave the run incomplete. Repeat the entire selector after correction.
Keep the public comparison, inert controls and ordinary pair separate.

The Modeled and Native profiles require the same 17 cases in order. The
trusted source of a run is separate from the provenance reported on the
wire. Only Modeled can accept the inert matrix, even if someone changes
every provenance field. This split contributes **0 of 17** qualifying
native observations. #510 owns production discovery, named binding,
exact liveness, native execution, full resource acceptance and all 17
qualifying native observations before public alias support can use that proof.

| Case | Required evidence |
|---|---|
| `N-provider` | Provider identity, naming forms, mount success and expected scoped probe error |
| `N-hint` | Hint and independently observed parent and exact name |
| `N-dir-existing` | Held parent, exact terminal name and existing object |
| `N-dir-missing` | Held parent and repeated absence of the same name |
| `N-outside` | Outside route and refusal at that route |
| `N-restricted-success` | Held and accessible controls, original and restricted access with successful lookup |
| `N-restricted-unavailable` | Both controls in both phases, expected permission denial at the restricted lookup |
| `N-long-inside` | Long route, terminal bytes and inside result |
| `N-long-outside` | Long route and outside refusal |
| `N-hardlink` | Both exact names and parent despite equal terminal identity |
| `N-selection-change` | Original and different Closing selection, then stop |
| `N-detached-directory` | Held directory and failed directory liveness |
| `N-detached-root` | Live directory, held root and failed root liveness |
| `N-deep` | Separate Initial and Closing depths, interior, leaf, reverse and rooted windows and both total and directory peaks |
| `N-transition` | Last live owners, matching release and zero owned before Closing, fresh generations on reuse |
| `N-headroom` | Eight distinct simultaneous spares alongside each reachable live set and all eight returned |
| `N-restoration` | Separate cleanup for each success and refusal, including both detached cases |

Each case carries the operand and kind. Observations identify pass, side,
owner and generation, operation and position. Check ordinal order, selection
source and naming form, typed objects with comparable mount IDs or specific
errors, and the exact stopping operation and owner. A refusal can be
`Complete` only with all its evidence. No later work may follow the stop
except cleanup. Resource keys distinguish the subject, outcome, pass,
window, depth and owner within each row. Check acquisitions, transfers,
closes and releases, caller slots, objects and both sets of flags, modes
and fixture and outer cleanup, including cases with zero activity. Both
summary rows also require their own cleanup.

The matrix controls first accept a complete Modeled report and check
byte-for-byte reception. Native must reject it solely for provenance.
Each omission must then produce the same exact deficit directly and
through reception. For example, removing `N-hint` gives
`MissingCase("N-hint")`. Removing just the restricted accessible check
gives `MissingObservation` with the case and slot. Removing a Closing leaf
sample from headroom gives `MissingResource` with the headroom row and the
full deep-case key. A missing interior item takes precedence over any
resulting shift in order. These inert depths, modes and counts set no
production limits.

**Ordinary baseline.** The fixture holds `repo` as root and
`repo/team/nested` as base. Require this order in each capable run.

| ID | Operand | Kind | Expected outcome |
|---|---|---|---|
| `regular-popped` | `../bin/plugin.py` | `Native` | `Confirmed` regular file under `team/bin` |
| `declared-gap` | `../missing/output` | `Native` | `MissingBuildOutput` for the intermediate name `missing` under live `team` |

**Run the checks.** Use Linux with a non-root owner, writable temporary
filesystem, stable Rust, the configured linker, `protoc`, nextest, Python
3.9 or newer and cached locked dependencies. The strict attachment check
needs native mount evidence on all three paths.

Use this worktree's own real `target/` directory. Run `cargo x build`
from the worktree root to build `target/debug/yinz`.

Load the preflight definition once in the same shell, then run
each labeled command separately from the worktree root. Each checks
locked offline metadata, output paths and both IPC contracts before
xtask. Stop on preflight failure and restore the missing prerequisite
before retrying. Require one selected passing test per command.

```sh
yinz_roster_preflight='
import json, os, subprocess, sys
from pathlib import Path
root = Path.cwd()
target = root / "target"
if any(k in os.environ for k in ("CARGO_TARGET_DIR","CARGO_BUILD_TARGET_DIR","CARGO_BUILD_BUILD_DIR")):
    sys.exit("unexpected Cargo directory override")
if not target.is_dir() or target.resolve() != target:
    sys.exit("need a private worktree target")
binary = target / "debug" / "yinz"
if binary.resolve() != binary or not binary.is_file() or not os.access(binary,os.X_OK):
    sys.exit("need the isolated native baseline build")
m = json.loads(subprocess.check_output(["cargo","metadata","--locked","--offline","--format-version","1"]))
if Path(m["workspace_root"]) != root or Path(m["target_directory"]) != target or Path(m.get("build_directory",str(target))) != target:
    sys.exit("unexpected Cargo workspace or output path")
os.execvp(sys.argv[1],sys.argv[1:])
'

# matrix
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=0 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::linux_roster_matrix)' --run-ignored default --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# resources
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=0 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::linux_roster_resources)' --run-ignored default --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# reception
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=0 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::linux_roster_reception)' --run-ignored default --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# accounting
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=0 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::linux_roster_accounting)' --run-ignored default --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# diagnostics
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=0 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::linux_roster_diagnostics)' --run-ignored default --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# guarded
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::linux_native_evidence_roster)' --run-ignored default --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# normal
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=0 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::linux_native_evidence_roster)' --run-ignored default --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# strict-attachment
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::strict_linux_attachment)' --run-ignored only --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# private directory roster
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_TEST_TMPDIR=target/issue-731-fixtures YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::linux_opaque_directory_roster)' --run-ignored only --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture

# public discovery and refusal
env -u YINZ_MANIFEST_PATH_CENSUS_CASE CARGO_NET_OFFLINE=true YINZ_TEST_TMPDIR=target/issue-731-fixtures YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 python3 -I -B -c "${yinz_roster_preflight:?define preflight first}" cargo --locked --offline x test -- --locked --offline -p yinz-config --lib -E 'test(=plugin_manifest::path_tests::strict_linux_opaque_public)' --run-ignored only --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture
```

Record the commit, host, filesystem, command, output and status separately
for guarded, normal and strict-attachment. The ignored strict audit is
independent of both ordinary invocations. Check discovery and validation
agreement through closing on `./target/release/my-plugin`,
`../shared/plugin.py` and `plugin.py`, including nested recovery and replay.
Require `strict=true, completed 3/3`. Record optional native scoped results,
fallback errnos and any unavailable branches separately from forced and
synthetic controls. This audit emits no ordinary roster.

Guarded and normal each measure their own layout.
Search and enumeration must
recover `team` and `nested`. Held and named statx results must identify the
same objects with type, inode and comparable mount IDs. The live parent
needs a usable `NAME_MAX` for both suffix names. The isolated child caps
the inherited soft `RLIMIT_NOFILE` at 64. After fixture holds, it needs 11
free slots for three validation descriptors and eight caller descriptors.
Scoped opens may use the existing ordinary retry only when the
scoped operation is unsupported (`ENOSYS`, `EOPNOTSUPP` or `EINVAL`).

**Complete.** Require one selected passing test. Read whole lines beginning
with `YINZ_PATH_ROSTER ` from that invocation. The parent checks child exit
and decodes the same typed report the child verified before emission.
Expect a `Preflight` line with `Measured`, exactly one `Case` line per ID
with `kind` equal to `Native`, `status` equal to `Complete` and `restored`
true, then `YINZ_PATH_ROSTER "Restored"`. The measurements include filesystem
magic and device, effective IDs, owners, modes, link counts, statx masks
and mount kind and ID, lookup and scoped results, name limit, inherited
soft and hard limits, effective limit and occupied, available, required
and simultaneously opened slots.

Each dispatch tuple gives its ordinal, stage, side and observation.
`Initial` and `Closing` each start with a followed whole lookup and cover
`Original` and `Rooted`. Expect four matching no-follow terminals for the
regular file. The gap has two whole ENOENT results and four no-follow
candidate/recheck pairs, with `Candidate` first and `ReplayCandidate` on
the other walks. Check liveness and four agreeing `NameMax` calls.
Ordinals increase even when values match or descriptor numbers recur.
Each case reports the validation peak, spare slots, acquisitions and
releases, stream transfers and closes. Restoration covers fd-to-object
identity and flags after each case and the outer inventory after teardown.

**Incomplete or failed.** Reject missing, malformed, unexpected, repeated
or mismatched records and any validation or cleanup failure. Inspect the
reported case and operation, correct the fixture or verifier and rerun
the entire selector. Never combine partial runs, count generic census
messages or use historical host observations. Scripted reads,
forced retries and edited replies cannot fill native slots.

**Unavailable.** An ordinary run may report a measured prerequisite
failure after clean teardown with zero completed cases. It supplies no
attestation. Check the operation, observed value or errno and required
capability. Use an owner and filesystem with the reported access and
statx support, or free the required descriptor slots, then rerun guarded.
The guarded check fails on unavailable prerequisites.

`BuildOutput` remains provisional. No runner or build executes here.
Keep every run separate. Never pool reports.

#### Focused build-output checks

Run each guarded case independently. Use a real per-worktree target, current
IPC generation, cached locked dependencies, native Rust tools, a linker,
`protoc` and nextest. The ignored Cargo check also needs a writable private
temporary directory outside any workspace with no ancestor Cargo config.
It uses a fresh Cargo home and a clean offline child environment.

```sh
(
    export YINZ_REQUIRE_MANIFEST_PATH_FIXTURES=1 CARGO_NET_OFFLINE=true
    for case_name in layouts links parents permissions limits diagnostics conflicts recovery capabilities cutoffs resources closing_loss
    do
        cargo --locked --offline x test -- --locked --offline -p yinz-config --lib \
            -E "test(=plugin_manifest::path_tests::build_output_${case_name})" \
            --run-ignored default --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture || exit "$?"
    done
    for case_name in manifest_build_output_public_api manifest_cargo_fixture_cleanup manifest_cargo_build_output
    do
        mode=default
        if [ "$case_name" = manifest_cargo_build_output ]; then mode=only; fi
        cargo --locked --offline x test -- --locked --offline -p yinz-session --lib \
            -E "test(=file_plugins::${case_name})" --run-ignored "$mode" \
            --user-config-file none --no-tests fail -j 1 --retries 0 --no-capture || exit "$?"
    done
)
```

The #514 development run used x86_64 Linux 7.3.6-3-cachyos, uid 1000,
a btrfs checkout and target, tmpfs fixtures, Rust and Cargo 1.100.0,
nextest 0.9.148 and protoc 36.2. The locked native build and 37 separately
selected tests passed, including the 15 cases above, existing strict
consumer, confirmation, native reader, link and absence regressions,
Linux attachment and link checks, and both dependency graph checks.
Linux supplied unique mount IDs and successful scoped opens through closing
for all three attachment paths. An ordinary-only request returned ordinary
IDs. Bubblewrap with user namespaces and masked procfs passed for plain,
linked, dangling and outside paths. Search and enumeration denials were
effective. The measured limits were 255 name bytes and 4,096 path bytes.
A short relative gap succeeded with a 4,313-byte absolute spelling refused.
Both present and missing endpoints worked with a 2,009-byte operand and
a 3,003-byte link target whose flattened spelling was too long.

The listed-gap contradiction, changes in delivered metadata or limits,
closing selection loss and forced fallbacks used scripted observations on
stationary fixtures. The nested gap trace fit exactly in 221 units, or 233
with forced scoped retries, and peaked at three extra descriptors. The
listed gap required two units after a 49-unit prefix. Each one-short case
stopped before dispatch. macOS and APFS were not exercised in this run.

#405 owns manifest selection. #453 composes directory binding (#734),
bounded file reading (#733) and public declaration validation. #522 owns named
containment and closing confirmation, #518 platform attachment evidence, #517 link traversal, #514
missing build outputs and #731 the private Linux directory proof.
Optional alias integration (#510) must repeat all 17 Native cases together.
The ordinary file reader requires neither #510 nor #732.
#404 looks up and spawns runners,
#407 interprets provider files, and #420 starts and routes named workers.
#406 loads plugins, grants permissions and revalidates the prepared launch
operand before each spawn.

### Agent provider metadata

On Linux and macOS, `yinz hooks install`, `status` and `uninstall` accept
`--agent ./plugin.kdl` or the containing directory. Pass the same plugin path
for all three commands. The default `all` covers only built-in hook targets.
The optional `agent-provider` path resolves relative to the manifest under the
same containment rules.
Hook inspection reads up to 65,536 bytes of JSON in a separate file, validates
the decoded `AgentProvider` and reports the filename on failure. It runs no
build or plugin code. See the [hook example](AGENT_CLI.md#manifest-agent-plugins).

Live registration is independent of this file. A plugin loaded with
`shared true` and granted `RunCommands` can issue `RegisterAgentProvider` and
`RegisterProjectProvider`. Both registrations expire with their generation.
Project providers have no offline descriptor.

### Configured runner example

This manifest requires a configured runner named `python` that speaks the runner
protocol and a `plugin.py` file alongside `plugin.kdl`. The provider declaration
names a companion JSON file in the same directory. The runner must support both roles and advertise `workers`.
Advertise `render` for the visible pane. The grants are `ReadFiles` and
`PluginData`. See [permission spellings](#permissions).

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

**Decision** (Q2): Rust plugins use the `exec` runner plus the optional build
step. This example requires Cargo on the server's program search path and a
Rust project in the manifest directory with a binary target named `my-plugin`.
The binary speaks the runner protocol and the build writes it under
`target/release/`. Advertise `render`. The only grant is `ReadApplicationState`.

```kdl
runner "exec"
command "./target/release/my-plugin" "--mode" "stdio"
build "cargo" "build" "--release" "--bin" "my-plugin"
pane
permissions "ReadApplicationState"
name "My plugin"
version "1.0"
```

The standalone offline check built this dependency-free binary three times
without overriding Cargo's output directory. Before the first build the
gap was `target` at bytes `[2,8)`. Removing only the binary between checks
made `my-plugin` at `[17,26)` the gap. Moving only the release directory
aside made `release` at `[9,16)` the gap. Cargo created
`target/release/my-plugin` and strict validation confirmed it after each
build. The fixture never launched the binary.

For a standalone package with the usual Cargo output directory, the
executable is `./target/release/my-plugin`. For a prebuilt binary, omit
`build` and point `command` at the installed executable.

### Workspace member example

A workspace member in `plugins/my-plugin` can publish a copy of the shared
release binary inside its own manifest directory. Keep the launch path
inside that directory. Make `./build.sh` executable and put it beside
`plugin.kdl`. This requires `render` and grants no permissions.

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

Adjust the copy source for your workspace layout. Renaming a temporary
sibling publishes the replacement atomically while the old executable runs.

Only use trusted commands. Yinz runs the exact arguments in the physical
manifest directory with the server's access, without shell expansion.
A slashless program uses PATH. Each new launch, later client instance and
reload gets a fresh build. Initial peers share one build. One server
serializes builds for the same manifest through peer startup. Focusing an
existing instance skips the build. The deadline is 600 seconds. Stop or
session shutdown cancels the build and terminates its process group.
Yinz logs bounded stdout and stderr even on success.

Reload is asynchronous. The live plugin keeps serving until the command
succeeds and Yinz validates the launch. Another reload during a build is
refused. A build failure leaves a running plugin intact. Fix the cause
and reload again. Files written by a build are not rolled back. Guest
initialization can still fail after the switch. See [plugin logs](PLUGINS.md)
for status and attempted source lookup.

## Permissions

Use the exact [Permission list](PLUGIN_PROTOCOL.md#sdk-notation) under
`type Permission` in `yinz plugins docs protocol`. Manifest and wire names
use `ReadFiles` and `RunCommands`. Authoring tools can display `read_files`
and `run_commands`. These snake_case labels are invalid in `plugin.kdl`.

**Decision** (Q7): a manifest plugin declares its permissions in the manifest
and receives exactly that set at load, without a prompt. Nothing is written to
permissions.kdl. Runtime requests for subsets, including the empty set,
receive a private Granted result. A request containing any undeclared
permission receives Denied for the entire request. Neither result changes
the original grants, and cached grants never override the manifest.

**Decision**: the host check is unchanged. A command outside the set is refused
by the existing path (`dispatch` → `dispatch_command` →
`check_command_permission` → `run_plugin_command`), which stays the single route
for every runner.

for every runner.

#403 validates the declared permission names, #406 grants the permissions at
load and #407 interprets the separate agent-provider file.
