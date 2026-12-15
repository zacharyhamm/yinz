# Plugin runners and protocol v1

This document is the design contract for the plugin-runners program (#388).
The [typed manifest validator](#manifest) and the
[widget dependency boundary](#rust-widgets-in-a-runner) are in place. Issue #390
extracts the command decoder and compact command byte positions into the
engine-free `yinz-plugin-protocol` crate. Issue #456 adds the bare event and
synchronous byte-reply codecs. The host uses their writers, and Steel shares
their typed byte positions. Issue #458 adds the typed bare command encoder.
Issue #398 adds engine-free model selection and typed encoding and decoding for
every granted synchronous command success. Issue #516 connects production
dispatch and Steel callbacks to the same command-selected models.
The [Rust SDK](../yinz-plugin-sdk/src/lib.rs) (#410, #411, #412) runs a public v1
parent and named workers with synchronous hooks and optional owned callbacks. Its
[session-free test host](../yinz-plugin-sdk/src/testing.rs) uses the same driver.
See [dependencies and native checks](../yinz-plugin-sdk/DEPENDENCIES.md).

Linux and macOS sessions load manifest parents and Steel plugins.
[PLUGINS.md](PLUGINS.md) covers selection, reload and stop. See the
[Rust clock](PLUGINS.md#rust-clock) for a working SDK pane. Start with the
[runner walkthrough](#runner-walkthrough). In an installation use
`yinz plugins docs guide` for the complete clock, `yinz plugins docs sdk`
for [Rust and Harness](PLUGIN_SDK.md#rust-sdk), and `yinz plugins docs protocol`
for the [public schema and commands](PLUGIN_PROTOCOL.md).

A *runner* is a supervised child process that runs one plugin instance or one
named worker of that instance. The host talks to it over the protocol below.
The built-in Steel worker becomes one runner kind among several.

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

- Validate payloads in both directions with the matching checkout's
  `docs/schema/plugin-protocol-v1.schema.json`. Check command-selected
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

## Answers to the #388 open questions

The user answered these on 2026-12-09 through the issue-lifecycle controller.
Each record line is copied verbatim. The sections named after it follow it.

### Q1. Spike

**Answer** (user via controller, 2026-12-09): #388 default. No throwaway spike; the #397 conformance fixture runner, driven by #401 through the real host, provides the evidence.

Applied in the preamble.

### Q2. Rust plugins

**Answer** (user via controller, 2026-12-09): #388 default. exec plus the optional manifest build step (#408).

Applied in [Manifest](#manifest).

### Q3. SDK distribution

**Answer** (user via controller, 2026-12-09): Split yinz-types first. #206 splits yinz-types before the SDK ships so the SDK's dependency tree stays small; how the SDK is distributed follows that split.

This differs from the #388 default. Applied in the
[inventory](#inventory-of-scheme-specific-couplings) row for `yinz-tile`.

### Q4. Host-driven only

**Answer** (user via controller, 2026-12-09): #388 default. Yes; in v1 a runner cannot wake the host between calls.

Applied in [Call model](#call-model), [Deferred rendering](#deferred-rendering)
and [Named workers](#named-workers).

### Q5. Manifest scope

**Answer** (user via controller, 2026-12-09): #388 default. Yes; Steel plugins keep source declarations and get no manifest.

Applied in [Manifest](#manifest).

### Q6. Agent provider

**Answer** (user via controller, 2026-12-09): #388 default. A JSON file named by the manifest (#407).

Applied in [Manifest](#manifest).

### Q7. Permissions

**Answer** (user via controller, 2026-12-09): #388 default. Yes; non-Steel plugins get their declared permissions without a prompt, and nothing is written to permissions.kdl.

Applied in [Permissions](#permissions).

### Q8. Custom runner limits

**Answer** (user via controller, 2026-12-09): #388 default. Yes; the host closes inherited descriptors at spawn and applies no memory limit.

Applied in [Runners](#runners).

### Q9. Protocol document

**Answer** (user via controller, 2026-12-09): Generate from schema. #400 generates the CommandArgs, EventPayloads and CommandReplies tables of docs/PLUGIN_PROTOCOL.md from the typed schema.

This differs from the #388 default. Applied in [Call model](#call-model) and the
inventory.

### Q10. Custom runner config

**Answer** (user via controller, 2026-12-09): #388 default. Yes; a top-level plugin_runners { ... } block in config.kdl.

Applied in [Runners](#runners).

## Verifying Steel startup

The startup tests (#556) use the real Steel parent on Linux and macOS.
Each selection starts one direct child. The admitted test image stays
open throughout the run. Linux checks the executing device and inode
through procfs. macOS checks the loaded CPU type, subtype and build UUID
against the file. A fresh challenge after exec checks the case, image,
parent, leader and sequence before the evaluator can run. Keep the
artifacts stationary for the entire selection.

Use the preflight, prebuild and exact timed command under
[Verifying Steel after Ready](#verifying-steel-after-ready). Set
`case_name=worker::client::tests::worker_startup_pending` for the first
case. Repeat separately for each suffix in the table, replacing only
`pending` in the name. Ordinary qualified unit runs check the same native
observations. Startup requires the xtask receipt even without timing.

| Suffixes after `worker_startup_` | Required observation |
|---|---|
| `pending`, `refused` | Independent cutoff before first publication or while waiting for exec permission |
| `revoked`, `exec_revoked` | Cancellation before the promotion or exec grant |
| `promotion_queued`, `exec_queued` | Cancellation after a full grant write and before the child reads it |
| `short_publication`, `short_ack` | Truncated child record before or after verified group creation |
| `short_promotion_grant`, `short_exec_grant` | Truncated parent permission followed by EOF |
| `exec_enoent`, `witness_closed` | Genuine missing executable with the diagnostic reader open or closed |
| `before_ready`, `unpublished` | Original receive deadline before the first Ready byte or panic while Process owns the unpublished child |
| `report_stop`, `report_unwind` | Unread final error or observer unwind with an unread cancellation and a live child |
| `late_child` | Successful return from spawn after cancellation, report and controller join |

A complete atomic write commits just one permission. Closing its pipe
leaves queued bytes readable. The owner compares each decision with the
child's receipt through EOF. The controller can cancel further grants,
evaluation and delivery independently of the synchronous launch. On a
spawn error the test observes std's own wait. On success only the original
Process consumes the exit. Both require an independent ECHILD check.
The controller, owner and caller must all finish and join.

The awake clock starts before admission. Pending and refused expire at
6 seconds. Reach the other bootstrap gates and start the receive by 10
seconds. Finish the late return and ordinary launch results by 15 seconds.
The private child has a 20 second fallback cutoff and cleanup including
joins has 25 seconds. For `before_ready` the real 30 second receive must
expire, with result and reap by 42 seconds, fallback at 45 and joins by 48.
The timed runner checks a single successful `STEEL556` record and the
same 54 second emission, 60 second runner and 6 second overhead limits
as the running tests.

Follow [admission recovery](#recovering-from-a-steel-admission-refusal)
for missing receipts. For a failed ownership or timing check retain the
complete output, check platform support and inspect the first missing or
late transition. A fallback, retry or missing native wait fails verification.
Qualify each platform separately. The retained production worker below
remains the confinement control.

## Verifying Steel after Ready

The Steel parent tests (#531) start observing ownership at the worker's
framed `Ready`. Startup and pending exec are tracked separately in #556.
Seven cases run a private copy of the current Steel libtest process. They
use the real worker loop, codec and parent with fixed test expressions. The
child keeps an independent control reader even during a callback. A separate
large round trip runs the retained production Yinz executable with its usual
confinement. The private transport tests cannot establish confinement.

The deadline and cancellation cases require the sender itself to hit a full
pipe and finish a positive-timeout poll with no readiness. The parent observes
the native wait performed by Rust's `Child` and checks that the same PID is no
longer waitable before releasing the runtime. Only the rescue case suppresses
the normal kill attempts. It needs an isolated test process, an available
`SIGUSR1` disposition, and two interrupted blocking waits followed by retries.
The fixture then exits through its control channel. Losing that channel while
the evaluator awaits a host reply is a separate test with a distinct status.

Use a native debug build with a private worktree target, stable Rust, cached
locked dependencies, Python 3, protoc and cargo-nextest 0.9.148. Linux needs
procfs and the configured linker. macOS needs Xcode command line tools and
a native 64-bit Mach-O test image with a build UUID. Both require normal
child wait semantics and a Rust standard library that calls the observed
`waitpid` symbol. The initial x86-64 Linux run observed both blocking and
nonblocking consumption, including the interrupted retries. Native macOS
qualification is outstanding. The shared uptime clocks exclude suspend.
The measurements cover awake execution.

Before **each** codegen-capable xtask invocation check both contracts from
the workspace root. Stop if either check fails.

```sh
cargo metadata --locked --offline --format-version 1 >/dev/null &&
python3 -I yinz-steel/src/unit/check_worker_native.py --freshness-only
```

For locked offline builds and focused Steel checks, use the guard to run
both checks before handing the original command to Cargo. For example,

```sh
env CARGO_NET_OFFLINE=true python3 -I yinz-steel/src/unit/check_worker_native.py --exec-xtask \
  cargo --locked --offline x build -- --locked --offline
```

Repeat the preflight before the test. This example checks the actual
interruption and includes the timing verdict.

```sh
case_name=worker::client::tests::worker_send_cancellation_releases_a_full_input_pipe
env CARGO_NET_OFFLINE=true YINZ_STEEL_TIMED_CASE="$case_name" \
  python3 -I yinz-steel/src/unit/check_worker_native.py --exec-xtask \
  cargo --locked --offline x test -- --locked --offline -p yinz-steel --lib \
  -E "package(=yinz-steel) & binary(=yinz_steel) & test(=$case_name)" \
  --user-config-file none --run-ignored default -j 1 --no-tests fail --retries 0 \
  --success-output immediate --status-level pass --final-status-level none \
  --color never --show-progress none
```

Repeat with each name in the first unit override in `.config/nextest.toml`
and the first name in the second override. Both rules reserve the full
global pool. The private group additionally limits concurrency to one and
identifies a matching rule at runtime. xtask passes a read-only snapshot
of the checked policy. Missing run evidence, a different profile, an
unsupported invocation, runner substitution or xtask's Cargo fallback
prevents private fixture launch. Other tests retain ordinary dispatch.
Direct bare Cargo can exercise a single #531 case with its full name and
`-- --exact`, including rescue. That mode provides no scheduling verdict.

The timed check requires one matching pass and a complete phase record.
Ready and enrollment have 10 seconds, work 35, independent child exit 40,
and cleanup and joins 48, all from the same origin. The native report must
finish by 54 seconds. Runner time must stay below 60 seconds with at most
6 seconds overhead, including the displayed time's rounding allowance.
Build time and termination grace do not extend those limits.

### Recovering from a Steel admission refusal

A timed refusal stops xtask before it starts Nextest. In an ordinary run,
xtask forwards the selection and the affected Steel test reports the reason
before it starts a worker. An entry test prerequisite failure means its
positive control failed before it could check individual invalid inputs.

* An exported `NEXTEST_RETRIES` blocks qualification even
  when its value is `0` and the command includes `--retries 0`. Run
  `unset NEXTEST_RETRIES` or add `-u NEXTEST_RETRIES` immediately after
  `env` in the example. Keep the explicit `--retries 0`. The only allowed
  Nextest variables in the launching shell are `NEXTEST_TEST_THREADS`,
  `NEXTEST_SHOW_PROGRESS`, `NEXTEST_STATUS_LEVEL`, `NEXTEST_SUCCESS_OUTPUT`
  and `NEXTEST_FAILURE_OUTPUT`. Clear any other variable named in a refusal,
  including Cargo target, runner, alias or Rust compiler wrapper overrides.
* Remove unsupported options such as
  `--no-input-handler`. Use `--user-config-file none` to bypass a Nextest
  user config. For a Cargo config refusal, check the indicated file for
  overrides. The workspace policy must be a regular `.config/nextest.toml`
  with the checked Steel rules. Let xtask create the read-only snapshot.
* Check `cargo nextest --version` in the same
  shell and select cargo-nextest 0.9.148. The Cargo fallback lacks the
  Nextest run ID and scheduling evidence the entry test requires.

Repeat the preflight and retry the original selection with the correction.
For timing, use the exact argument order above. For an ordinary run, leave
`YINZ_STEEL_TIMED_CASE` unset.

## Wire format

The shared `yinz_plugin_protocol::frame` module provides checked header and
total-size operations for incremental receivers, blocking byte and JSON I/O,
and bounded JSON encoding. The Steel child uses this API through #515. The
Steel parent stages complete requests and callback replies with the shared
encoder and validates buffered response headers with the same codec (#526).
The optional raw runner exchange (#523) uses the same checked sizes.

The Steel child reads and writes compact tagged JSON frames over stdin and
stdout using the shared codec in `yinz-plugin-protocol/src/frame.rs`. The
public serde contract lives in `yinz_plugin_protocol::v1`. See the [host](../yinz-plugin-protocol/src/unit/v1/host.json) and [runner](../yinz-plugin-protocol/src/unit/v1/runner.json) goldens.
Each frame starts with an unsigned four-byte big-endian payload length. The
inclusive encoded JSON payload limit is 100,663,296 bytes (96 MiB). The maximum
complete frame is 100,663,300 bytes including the prefix. The worker keeps up to
64 KiB of stderr and uses a 30 s call deadline (`yinz-steel/src/worker/mod.rs`).

### Turn ownership and Steel negotiation

Every frame contains one externally tagged JSON value. Variant names use
PascalCase, unit variants are strings and object fields use snake_case.
Unsigned `exchange_id` starts at 1 on Hello and Ready. Initialize and each
Call grant the exact successor. HostCall consumes that grant. HostReply
echoes it and issues the successor as `next_id`, even for a caught error.
The next callback or Finished echoes the new ID. No counter wraps. The
target `generation` on Call identifies the process instance independently.

After synchronous spawn and pipe acquisition the host starts a 30 second
budget before encoding Hello. Each operation starts its own absolute budget
before staging. Only measured synchronous host handling extends it. Readers
check retained and immediately available partial input at turn boundaries.
These checks can detect observed surplus. A delayed response still has to
pass the grant check. Protocol failure, interrupted I/O or expiry retires the
process group. Unsent local admission errors and valid guest errors keep
the stream synchronized.

After verifying the running installation and retaining its executable,
the host can offer `host.extensions: ["yinz-steel-native/1"]`. It requires an
exact acknowledgment in capabilities from the same Steel build. Explicit
unverified overrides use plain Hello. Negotiation never retries an old peer.
Both directions use public framing whenever representable. The private
exception preserves standalone Steel admission at the original limit.
Each private record adds 20 bytes before the framed JSON, ASCII `YZC1`
followed by big-endian u64 current and next grants. Next is zero except
on HostReply and ContinueInit. The maximum is 100,663,320 bytes, or
100,663,345 with the following acting prelude. The raw exchange has no
private mode.

### Private Steel actor prelude (#608)

Only a negotiated overflow request with an acting client has a 25-byte prelude
immediately before the unchanged frame. The inner acting request is at
most 100,663,325 bytes. An actorless request starts at the length word and
still fits in 100,663,300 bytes. The child recognizes the prelude only at
an outer request boundary. No prelude is valid on nested replies, startup,
responses, shared raw exchanges or public v1 frames.

| Offset | Bytes | Meaning |
|---|---|---|
| 0 | 4 | ASCII `YZA1` (1,499,087,153 as an invalid big-endian length) |
| 4 | 1 | 1 enter numeric, 2 enter attached, 3 restore numeric, 4 restore attached |
| 5 | 4 | Unsigned big-endian client number, including zero |
| 9 | 16 | UUID bytes in canonical order for attached clients, zero padding for numeric clients |
| 25 | 4 | Original big-endian JSON length, followed by that many bytes |

All-zero UUIDs still identify attachments. Each operation uses one request
and one exchange. The host stages the original JSON and checks the prelude
before writing either. Local refusal sends no bytes, runs no entry hook and
leaves the group unchanged. Only a validated terminal response publishes
that operation's captures. A failed transfer cannot publish partial entry
output. Earlier completed captures, dispatched commands and independent
stderr diagnostics retain their effects.

The worker selects both SDK actor fields with the original rooted setter
before calling the live `yinz-async-enter` binding once for a fresh delivery.
It drains both ports locally and checks the discarded return against its
original standalone Value budget (30 bytes plus encoded value). Failure
stops the operation before its body or state sample. A saved transport
reservation failure takes priority, followed by guest error, display read
and log read. The host receives the successful captures on ordinary failure.
Only an acting exchange can return `Ent` or `CompactEnt`, with the same
message and size rules as `Err` and `CompactErr`. A required result pair
uses plain `Prefix(Ent)` and an immediate terminal reference.

After success the setter reasserts the selected actor. Subsequent private
answers, Tick after answers, REPL Poll and Cancel use the setter alone for
outer entry. Scheme may still call the live binding while switching to a
saved job or cleanup origin and back. The first private answer before Tick
enters its requester. Each cleanup reply enters its own actor afresh and
Cancel restores the unload actor. An unsent Eval can still be followed by
a restore-only Tick, using Call when no request has completed. An entry
failure on Eval skips polling.

### Private Steel operations and results

Steel `Initialize` carries the host-scanned entry text, diagnostic
path, selected entry and optional repository root, and plugin location with
the selected Git commit. After process confinement the child opens the root,
freezes installed builtin sources and resolves imports and plugin locations
locally. Each parent and named worker keeps its host installation read guard
through validated module evaluation. Startup `Ready` precedes graph loading.
Later evaluations, including REPL calls, reuse that root with fresh graph
accounting. Root setup errors carry the message and ordered causes separately
from ordinary evaluation error strings.

The public terminal is Finished. There are no output or log requests.
The omitted group starts a callback budget. `continue` continues both ports
and the REPL's `reset_display` wraps Tick and continues only
the log budget. Each operation transfers its own display. Render clears stale
display and entry writes only after entry succeeds. Entry and body share
port charges and publish their fragments together. Deferred web diagnostics
follow all raw log lines.
The host replaces the provisional web suffix when later writes change it
and publishes the final lines once under the plugin's source identity.

The original standalone JSON size still determines eligibility. For render
text that means 31 bytes plus the JSON-escaped content, even for a direct lifecycle
return. Eval includes formatted values and all pending display, including
actor entry. An oversized standalone result returns the same transport-limit
error with both captures. A distinct Eval fallback records that the successful
evaluation already consumed its display. The worker remains usable. The host
checks ordinary display once per callback against the original Text limit
before logging it. On overflow it omits that display, keeps the separate logs
and gives a guest error precedence over the output error.

The worker can compact typed strings using base64 without interpreting
objects inside guest JSON. Only when an eligible result still cannot fit
with its captures does the child stage a plain result-only `Prefix` and an
immediately following private `SFinish1` referencing it. Both carry the same grant. This includes large render
frames and errors. Both frames must fit separately. The child stages both
before writing and flushes once. The parent validates the operation, original
size, need for the pair and both captures before publishing anything. Both
reads share the original deadline. A missing, redundant or mismatched prefix,
intervening callback or incomplete pair retires the worker.

When an operation returns, the child reports the earliest callback
reservation failure with its original typed cause before staging any `Finished`.
A failed reservation for a callback reply leaves the body unread, so the child
retires before reading another `Call`.

For worker binding, `Message` and `Event`, the child first stages
the evaluated callback's original `Finished(Ok(Value))` locally. Even a
discarded return must fit both the Scheme bridge and the encoded frame,
including JSON escapes. On overflow the child sends the usual bounded
error with both captures. On success it discards the staged bytes and value
before reading the worker state and sending the lifecycle reply.

For Steel only, if the first reservation failure occurs while encoding a
callback request, the worker also writes a diagnostic to its dedicated stderr
pipe before returning a catchable error to Scheme. The record starts with RS
(0x1e), then `YINZ-STEEL/1 CallbackRequest <kind> EncodeReserve TryReserveError <detail>`,
then US LF (0x1f 0x0a). The kind is `HostCall`. The detail is 1–256 printable ASCII
bytes from the allocation error, with `detail unavailable` as a fallback. The worker uses stack storage
and attempts one whole nonblocking write at a time, with at most four attempts
and a total poll budget of 100 ms. Delivery is best effort. A broken or full
pipe leaves the original error in the worker and the normal parent deadline
in effect.

The parent scans even after retaining the first 64 KiB of ordinary stderr.
Incomplete and invalid records count as ordinary bytes. The first complete
record takes precedence over ordinary diagnostics and triggers retirement
through the existing process owner, even if the guest never returns. Only an
observed exit or stdout EOF adds that evidence to the diagnostic. Cleanup
does not supply the cause.

The plugin host reports newly retained ordinary bytes on a failed operation
(including a recoverable guest error) and on retirement, starting before Ready.
Successful calls defer reporting. Each byte gets one best-effort attempt within
the same 64 KiB lifetime budget, separate from display and log captures.
Only a suffix that could still complete a reserved record stays provisional.
A contradiction, even beyond the cap and without a newline, makes its retained
bytes eligible immediately. Complete valid records never enter this log.

After a transport failure the owner retires the process before taking a bounded
nonblocking stderr snapshot with the exit drain limits below. If stderr remains
open, disposal takes one last snapshot and reports any incomplete suffix.
Neither late records nor logging failures change the selected error. Idle
interruptions leave queued bytes for disposal. Refused calls do no extra I/O.

Live drains make at most 16 reads of up to 4096 bytes. Without a record,
the deadline check still precedes the child status check. After observing
exit or stdout EOF, the parent drains again without waiting for pipe closure.
It reads up to the larger of 64 KiB and the queued byte count at that point
(64 KiB if unavailable), allowing up to 16 interruptions. A final read error
cannot replace an observed status or complete record. Otherwise live and EOF
read errors propagate.

On Linux and macOS, enable the `process-supervisor` Cargo feature on
`yinz-plugin-protocol` to use its `supervisor` module (#512). The module owns
the direct child and its original process group, spawns a supplied command and
hands three owned nonblocking pipes to the caller. It confirms exit
without reaping, makes the final saved-group signal attempt while the child
identity is still reserved, then reaps. Setup failures preserve the initiating
error and provide a cleanup retry owner when needed.

Steel enables this feature on Linux and macOS (#391). Other Unix targets
retain the local Steel client. The public worker API and message types are
shared. The compilation worker remains independent.

**Host process handle (#401).** `PluginProcess` keeps a supervised
`yinz_steel::runner_client::Client` on the generation's executor. A fresh
`RunnerSpec` supplies either the Steel recipe or a public command with exact
OS arguments, root, optional entry and opaque JSON. The host supplies identity,
role, generation and server metadata. The [registry](#runners) supplies a
fresh spec for each role. Only a retained, verified Steel image can offer
native compatibility. Paths and overrides use public v1 even for Steel.
The host selects Steel for Scheme files and uses public v1 for manifest
parents. The independent v1 peer exercises both manifest launch forms.

**Attached Steel worker.** Before reading the typed Ready response,
`WorkerRuntime` attaches to a fresh Steel-compatible exchange. The runtime
owns the pipes and parser. Interrupt handles share only the supervisor and
stop request. Interruption synchronously retires the worker even while idle
or in a host callback. A confirmed natural exit uses a nonblocking consuming
wait after the final group decision. A pending reap retries without another
signal.

The 30-second deadline starts before request staging and extends only by
time spent handling host calls. The exchange writes the optional prelude
and frame length as one header for the staged payload. It keeps up to 8192
bytes of read-ahead and grows the body as bytes arrive. It can return an
already admitted buffered reply without
I/O. Fresh bytes must pass a live diagnostic drain and deadline check before
decoding. After a poll or an incomplete read it tries stdout again before
checking exit. Actual EOF and broken input fail immediately. A quiet open
pipe can still reveal a natural exit through the status check.

The attached exchange hands the original I/O error to Steel for context
and downcasting. An unsent local staging error or ordinary `Finished(Err)`
keeps the worker synchronized. Failed startup, transport, callback reply
staging or typed decoding retires it. Only the standalone raw policies below
share stored errors and support terminal output recovery.

The same feature exposes `exchange::FrameExchange`. Pass a `Command` and
`FrameCodec` to `spawn` for the neutral policy (#523) or to
`spawn_steel_compatible` for Steel ordering (#548). The choice lasts for
the lifetime of the exchange. The caller must arrange nonterminating SIGPIPE
handling, allow private process-group setup and give the supervisor exclusive
wait authority. Avoid broad waiters and automatic SIGCHLD reaping. The
exchange owns the three pipes. Each `send` or `receive` takes an absolute
`Instant` and a shared `Interrupt`. Trip any clone to interrupt the operation.
Use a fresh token for the next call. Polls round up to milliseconds and
last at most 10 ms per tick, even with no descriptors. Native retirement
can still wait for kernel termination after an accepted direct SIGKILL.

A local size rejection leaves the stream usable. Send one frame at a time
and arrange for the runner to consume input during a send. The exchange
writes the header and payload separately and reads only the current frame.
Polls watch the active direction and any open stderr pipe.

**Neutral policy.** A complete
transfer wins over racing controls. For unfinished work, interruption takes
priority over expiry, then child exit. At stdout EOF or EPIPE the exchange
closes stdin, drains diagnostics and checks for exit before controls. EPIPE
can stage one checked reply. The initiating write or truncation error stays
primary. At clean EOF the selected wait result is primary. A fatal stderr
read otherwise ends live work while preserving aligned stdout.

**Steel-compatible policy.** Establish the absolute deadline before staging.
Only the caller adjusts it for time in host callbacks. The operation token
is separate from Steel's process interrupt handle. Recovering raw output
never makes a failed or interrupted Steel worker reusable.

- Before each write, drain stderr, check the deadline, check the token,
  then observe the child. After a running result, check only the token.
  Expiry during that observation still permits this write. A fatal write,
  including EPIPE, ends live work immediately with its original cause.
  Would-block leads directly to a bounded wait. Progress, interrupted
  syscalls and nonfatal waits each require a fresh stderr drain. Even the
  last accepted byte can be followed by a fatal drain error. Otherwise
  a finished send succeeds despite later expiry or interruption. Each
  retry starts with its own full check against the original deadline.
- Inspect buffered faults and replies first. A pre-tripped token prevents
  the first live read. With a clear token and an empty parser, attempt
  stdout even at expiry. Fatal reads keep their original cause. On EOF,
  record any header or body truncation, drain stderr and stop. A drain
  failure takes priority. Clean live EOF reports a header read ending
  unexpectedly, without a sticky parser fault.
- Keep each positive read, drain stderr and check expiry before validating
  a newly complete header. Invalid lengths become sticky. A checked empty
  frame or complete body wins over a racing interrupt. For unfinished work
  check the token and child before reserving space or reading again.
  Recovery validates a deferred header before further I/O.
- On stdout would-block, check stderr, deadline, token and child before
  waiting. Even if expiry during that observation leaves no time to poll,
  drain live stderr again before selecting expiry. Readiness, timeout and
  interrupted polls follow the same rule. Check controls and child status
  before the next read. Completed live transfers also check status and
  retire an exited child before returning, preserving the transfer result
  and any queued replies.

**Both policies.** Only actual I/O establishes `stdout_eof()` or
`broken_input()`. A poll hangup alone leaves those facts unchanged.
Inspect `terminal()` for the primary cause, neutral closure decision, first native
observation and actual cleanup outcome. Only `retry_cleanup()` retries
Pending cleanup. Lost means wait authority was lost. Terminal sends refuse
further transfers. Receive still returns available frames in order. A
complete slot needs no further I/O, even with expired controls. Fresh
controls can stop unfinished terminal reads without discarding progress.
A quiet Pending stream can resume. After reap or loss, EOF or the first
would-block ends the stream permanently. Incomplete headers and bodies
produce distinct sticky errors available through `inbound_error()`.

`diagnostics()` retains the first 64 KiB of stderr. Each live batch makes
up to 16 reads of at most 4096 bytes, discarding excess. Final collection
allows one attempt per remaining byte plus 16, stopping at capacity, EOF,
would-block, failure or the sixteenth interruption. `diagnostic_error()`
retains a read failure independently. The native exchange unit fixtures
use Python 3 and private pipes and socketpairs.

The native acceptance matrix (#527) exercises explicit retirement and Drop
while the leader is live, after a natural exit, and after reading that natural
exit through public status. To certify a Linux or macOS host, run this block
from the repository root. Both commands must succeed. The native run starts
only after the roster check verifies that all six cases are runnable.

```sh
env CARGO_NET_OFFLINE=true python3 -I yinz-plugin-protocol/src/unit/check_supervisor_native_roster.py \
  'binary(=supervisor_native) & (test(=retire_live) + test(=retire_natural_unobserved) + test(=retire_natural_observed) + test(=drop_live) + test(=drop_natural_unobserved) + test(=drop_natural_observed))' &&
env CARGO_NET_OFFLINE=true cargo x test -- --locked --offline \
  -p yinz-plugin-protocol --no-default-features \
  --features process-supervisor,test-support --test supervisor_native \
  -E 'binary(=supervisor_native) & (test(=retire_live) + test(=retire_natural_unobserved) + test(=retire_natural_observed) + test(=drop_live) + test(=drop_natural_unobserved) + test(=drop_natural_observed))' \
  --run-ignored default -j 1 --no-tests fail
```

For a standalone native run, copy the second command.

Both checks use the `process-supervisor,test-support` features, stable Rust
and Cargo, cargo-nextest, a worktree-local `target/`, the configured native
linker, and locally cached locked registry and Git dependencies. The roster
check also needs Python 3. The runtime fixtures use `/bin/sh`. Before running
the selected tests, `cargo x test` can regenerate stale protobuf outputs with
`protoc` and builds the root Yinz binary. The bundled OpenSSL build uses a C
compiler, make and Perl. [Build instructions](../README.md#install)

| Rule | Status |
|---|---|
| A frame is a 4-byte big-endian unsigned length followed by that many bytes of UTF-8 JSON. The host writes frames to the runner's stdin and reads them from its stdout. The [private Steel actor prelude](#private-steel-actor-prelude-608) is outside the frame and excluded from v1. | **Decision** |
| stderr carries diagnostics only. The host keeps at most the advertised stderr bound and logs it under the plugin's source identity. stderr never carries frames. | **Decision** |
| Typed byte positions can use the existing `{"$yinz-bytes": base64}` marker at the command, event and reply positions below. An ordinary JSON object with the same key stays unchanged. #399 covers event positions. #400 covers command and reply positions. | **Decision** |
| Limits are values the host advertises in `Hello`. The v1 defaults are a 96 MiB payload cap, 64 KiB stderr bound and 30 s call deadline. The host fails the call if a runner exceeds the advertised payload cap. | **Decision** |
| Pending Steel issue #29 changes the render budget carried through worker IPC. Because limits are advertised, this document stays valid whatever #29 settles; the v1 default values may change with it. | **Open** (default: the values above; settled by #29) |
| The [v1 schema](schema/plugin-protocol-v1.schema.json) specifies public messages, events, commands and granted replies. Serde external tags use a string for a unit variant and a single-key object for a payload. | **Decision** (#399, #400) |

**Implemented (#390, #458)** · `yinz_plugin_protocol::encode_command` consumes
a typed `PluginCommand` and returns a fallible bare `serde_json::Value`.
`decode_command` consumes the same bare value and accepts the compatibility
forms below. Unit commands such as `"GetPluginIds"` are bare string tags.
Ordinary metadata and opaque JSON retain their serde shapes, including JSON
objects that happen to contain a `$yinz-bytes` key. Steel sends the acting client and private
permission request ID separately from the bare command.

**Implemented (#503, #458)** · The encoder calls
`validate_command_native_metadata(&command)` before staging bytes or serializing.
The validator reports native attachment generations, Warp recovery bytes,
terminal-state warnings and local turn watermarks with the offending field path.
Generationless clients remain numeric. The wire preserves the independent plugin
instance generation and ordinary Warp handoff state. The validator checks
`SetContextMenu` actions even when the item is disabled or a separator.
The encoder rejects nonfinite `DataValue::Real` and `SetTimeout` values.
The wire preserves every finite timeout, and the host decides whether it can
schedule that duration. The host also resolves selectors and enforces permissions.

| Command | Compact positions |
|---|---|
| `Write`, `FsWrite`, `WriteToPaneId`, `WebRequest` | `Write`, `FsWrite.contents`, `WriteToPaneId[0]`, `WebRequest[3]` |
| `RunAction[0]` | `Write.bytes`, `WriteToPaneId.bytes`, `PaneNameInput.input`, `TabNameInput.input`, `SearchInput.input`, `RenameTerminalPane.name`, `RenamePluginPane.name`, `RenameTab.name`, `RenamePaneByPaneId.name`, including under repeated `SkipConfirm.action` |
| `DataDefineEntity` | `def.attrs[*].default.Blob` |
| `DataFetch`, `DataCount`, `DataWatch` | Blob leaves in `request.filter` |
| `DataApply` | `mutations[*].Put.values[*][1].Blob` and `mutations[*].Update.values[*][1].Blob`, and Blob leaves in `Update.filter`, `Delete.filter` and `AssertRows.filter` with the direct Update exception below |

Predicate Blob leaves are at `Eq[1].Blob`, `Ne[1].Blob`, `Gt[1].Blob`,
`Gte[1].Blob`, `Lt[1].Blob`, `Lte[1].Blob` and `In[1][*].Blob`. These
suffixes also apply beneath `And[*]`, `Or[*]` and `Not`. The encoder and
Steel emit a numeric array for each of the six direct comparisons in an object-shaped
`Update.filter`. The same comparisons beneath another predicate, peer
`Delete` and `AssertRows` comparisons, and `In` use compact markers. The typed
Blob reader accepts markers and numeric arrays at all of these positions.

A positional `FetchRequest` uses `request[2]` for the filter in `DataFetch`,
`DataCount` and `DataWatch`. The same predicate suffixes apply there.
`DataDefineEntity` also accepts `def[2][*].default.Blob`,
`def.attrs[*][6].Blob` and `def[2][*][6].Blob`. Index 2 of `EntityDef` is
`attrs`, and index 6 of `AttrDef` is `default`. One definition can mix named
and positional attributes. These positional Blob leaves accept both input
shapes. Steel emits numeric arrays there and charges an item per byte. A
`Mutation::Update` payload requires an object.

The same Action byte leaves, including under repeated `SkipConfirm.action`,
use numeric arrays in `RebindKeys.keys_to_rebind[*][2][*]` and
`SetContextMenu.items[*].actions[*]`. The command encoder emits populated menu
action lists in order and omits empty lists. Menu events omit actions.
The reader also accepts positional menu items of the form
`[id, label, shortcut, actions, context, disabled, separator]`, including
lists that mix both item forms. The outer
`SetContextMenu` payload and tagged Action struct payloads require objects.
Steel charges an item per array byte, and the command reader rejects even a
valid marker at these Action leaves. `KeyWithModifier` also accepts
`[bare_key, key_modifiers]` in a keybinding or at `Write.key_with_modifier`.

For commands, compact markers and typed Blob fields have an inclusive 64 MiB
limit per decoded payload. The encoder checks legacy Update Blobs before
constructing their numeric arrays. Legacy direct byte arrays on input and
ordinary keybinding and menu Action arrays use the usual serde byte range.
The `FsWrite.contents` reader also accepts UTF-8 text. Steel's live command
bridge separately limits nesting to depth 64, counts up to 4,194,304 item
visits and caps aggregate charged bytes at 64 MiB. A bytevector costs four
charged bytes per byte, and metadata also counts toward the byte limit.
The bare command decoder can therefore accept a payload larger than the
bridge can send.

**Implemented (#456)** · The bare event and success-reply codecs use the
following compact positions. The Rust readers accept both a single-key
`{"$yinz-bytes": base64}` object and a legacy numeric array at each typed byte
position. Other fields follow their existing serde shapes.

| Event | Compact positions |
|---|---|
| `RunCommandResult` | `[1]` (stdout), `[2]` (stderr) |
| `WebRequestResult` | `[2]` (body) |
| `PaneOutput`, `RunCommandOutput` | `data` |
| `WebRequestStreamChunk` | `chunk` |
| `PluginDataChanged` | `rows.rows[*][*].Blob` |

`PaneRenderReport` uses canonical `terminal_N` and `plugin_N` keys, including
when both kinds share a number. Payload-free events stay string tags.
`ContextMenuRequested` and the click context in `ContextMenuItemSelected` omit
item actions. The reader defaults omitted actions to an empty list. Action
byte fields use numeric arrays in `UserAction[0]`, `ActionComplete[0]`,
`InitialKeybinds[*][1][*][1][*]` and `ModeUpdate.keybinds[*][1][*][1][*]`,
including actions wrapped in `SkipConfirm.action`.

| Reply command | Compact positions in the bare success |
|---|---|
| `FsRead` | The whole value |
| `DataFetch` | `rows[*][*].Blob` |
| `DataWatch` (initial handle) | `rows.rows[*][*].Blob` |
| `DataCatalog` | `[*].def.attrs[*].default.Blob` |
| `GetPaneGitProbe` | `metadata`, `config`. Pending is `null`. |

The caller supplies the reply's `CommandType`. Some bare values are valid for
several commands. For example, `[]` means empty legacy bytes for `FsRead` and
an empty catalog for `DataCatalog`. `reply_model`, `encode_typed_reply`, and
`decode_typed_reply` select the command's success model. The transitional
`encode_reply` and `decode_reply` API still carries all data outside the five
byte replies as opaque JSON. `has_typed_reply` identifies those five commands
for the Steel bridge. Host errors and worker framing have their own delivery
paths.

**Implemented (#520)** · Runners can deserialize six bare success replies using
owned models from `yinz_types` or `yinz_plugin_types`.

| Commands | Rust type |
|---|---|
| `InspectConfiguration`, `EditConfiguration` | `configuration::ConfigurationSnapshot` |
| `ProjectConfigRead`, `ProjectConfigWrite` | `project_config::Snapshot` |
| `GetSessionInventory` | `session_destination::Inventory` |
| `SwitchSessionDestination` | `session_destination::ClientReply` |

The snapshot requires the path-pattern `templates` map. Reply nodes hold open
JSON argument and property values and typed child nodes. The project snapshot
reader accepts an omitted `config.sections` as empty, and the writer always
includes it. A bare inventory defaults an omitted `current_server_only` to
false. Successful client inventories retain the supplied flag, which the stock
client sets to false. The host's unsupported-client fallback sets it to true.
A successful switch reply preserves the client's tag, including
`{"Inventory": ...}` when supplied. See the [protocol shapes](PLUGIN_PROTOCOL.md).

**Implemented (#516)** · Production handlers and the SDK use these six models.
The host checks each granted `TypedReply` against the incoming command and
projects the bare payload with `encode_host_reply`. It keeps producer-specific
null and error behavior, including serde's null for nonfinite native Real
values. The public SDK writer retains its strict validation. Direct callers
still receive `DecodedResponse`, with raw bytes for `FsRead` and JSON for
other results. Steel compacts the file buffer at the callback boundary.
Denied replies and errors remain separate from granted successes.
The host test harnesses observe granted replies across direct and queued
paths (#513). See the generated command and reply schemas (#400).

For the listed command byte envelopes, Rust readers also accept the
supported positional struct forms, mixed with named forms as needed. `DataRows.rows` and the initial
watch handle's `rows` can each occur at index 1. In catalog entries,
`DataEntityInfo.def`, `EntityDef.attrs` and `AttrDef.default` can occur at
indices 2, 2 and 6. Positional Git replies carry metadata and config at
indices 3 and 4. Tagged event struct payloads use objects. Steel converts
the canonical paths in the tables to bytevectors. A positional Git reply
through a bare callback retains Scheme lists for its byte arrays. At
wildcards Steel keeps its existing string-path matching, which also selects
numeric object keys like `"01"` in a bare callback. The Rust reader requires
actual arrays at wildcards.

The bare codecs have an inclusive 64 MiB decoded byte budget per event or
success reply, including legacy arrays. A Git reply has 64 MiB per field.
Steel separately charges all incoming binary fields against one 64 MiB
aggregate budget. `FsRead` produces at most 8 MiB, and the worker limits each
frame payload to 96 MiB of encoded JSON.

The host uses the event writer for parent updates, named workers and replies
drained during unload. Steel retains its existing Scheme hashes, lists and
`json-null`, including ordinary objects that resemble markers. The Rust SDK
decodes parent updates with the event reader and uses the typed success
reader for commands. Explicit raw calls preserve opaque JSON.

Frame kinds:

| Direction | Frame | Purpose | Status |
|---|---|---|---|
| host → runner | `Hello` | First frame; offers versions and limits | **Decision** |
| runner → host | `Ready` | Answers `Hello` | **Decision** |
| host → runner | `Initialize` | Binds the process to one plugin instance or worker | **Decision** |
| host → runner | `Call` | One operation from the tables below | **Decision** |
| runner → host | `HostCall` | A host command made during a call | **Decision** |
| host → runner | `HostReply` | The answer to one `HostCall` | **Decision** |
| runner → host | `Finished` | Ends the call in flight | **Decision** |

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
| `entry` | For Steel, the absolute Scheme entrypoint. For configured runners, the absolute path resolved from the manifest's `entrypoint` relative to the selected manifest directory. Absent for `exec`. | **Decision** |
| `root` | For Steel, the Scheme entrypoint directory or the pinned repository root for Git locations. For non-Steel runners, the selected manifest directory, which is also their working directory and base for relative manifest paths. A separate pinned Git root supplies containment for Git manifests. | **Decision** |
| `server` | Host-supplied binary and explicitly nullable session and incarnation. | **Decision** |
| `runner` | Runner payload, opaque to the host. Steel sends source, diagnostic path and root parameters with the resolved location. | **Decision** |

**Decision**: server metadata is supplied by the host before evaluation and
cannot be replaced through guest configuration or the runner payload
(`yinz-plugin-host/src/steel/CLAUDE.md`, Host authority).

**Decision**: `Initialize` evaluates the entry and has no host-call authority. A
`HostCall` during `Initialize` is refused with a diagnostic and `Initialize`
fails. *Today* module evaluation runs with `with_runtime(false)`
(`yinz-plugin-host/src/plugin_process/mod.rs`). Its result carries captured output and
diagnostics like every call result.

**Decision**: a failed `Initialize` disposes the process. The host does not send
`unload` to an instance that never initialized.

### Named initialization and capture limits

Steel evaluates once with host authority disabled and binds the selected
worker once on success. Strict named initialization has one deadline and
one Finished. The source guard remains held through validation. The
`worker_init` record has phase `eval` or `bind` and an `eval` record with
output and diagnostics. Top-level ports contain only bind data, empty
on module failure. Success includes initial busy. Each phase has its own
16 MiB display and 4 MiB log budget. Publish module display and diagnostics
before bind display and diagnostics, preserving partial lines.

Try all four UTF-8 strings first. On overflow select the shorter spelling
for each port, retaining text on ties. The alternative is the one-key object
`{"base64_utf8":"…"}` using canonical padded RFC 4648 standard base64 over
UTF-8. Its compact JSON cost is 18 + 4 × ceil(bytes / 3). At the production
limits the encoded data totals at most 55,924,064 bytes. Adding 1,024 bytes
for fixed fields and a bounded outcome fits 96 MiB. The test profile uses
8,192 bytes with 2,048 display and 256 log, giving 7,176 including reserve.
Only an unrepresentable strict named error can require the bounded message
`worker initialization error exceeds public frame limit` and
`InitErrorLimit` detail identifying setup, eval or bind. All four ports remain.

On the negotiated path an evaluated worker sends a private Evaluated
checkpoint. The host validates and publishes the module ports and releases
the source guard before ContinueInit grants the successor and starts a new
bind budget. Binding returns an ordinary terminal. If the complete by-value
Initialize alone exceeds the cap after all original parts qualify, send
SInit, SMeta and SRoot consecutively under one grant. The host retains the
configured location for that generation. Only this split uses the nonzero
generation as a connection-local location reference. The resolved source
always travels by value. The split costs at most 201,328,712 bytes.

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
*Today* Steel polls during load, update, pipe, palette and web delivery.
The worker also polls on `Tick` and as part of `PermissionResult`,
including an unknown request id. It does not poll on render, retirement,
unload, status or cancellation.

**Decision**: every `Call` names its operation, its acting client and the
generation it is addressed to. A call addressed to a stale generation is dropped
by the host before it is sent.

**Decision**: host calls nest inside a call. A `HostCall` carries the command,
the acting client it acts for and an optional permission-request id. The runner
waits for the matching `HostReply` before it continues.

**Implemented (#394)** · The private Steel protocol uses tag `H` with separate
`actor`, `permission_id` and `command` fields for scoped callbacks, including
detached callbacks with a null actor. Only unscoped calls use the compact
`HostCall` tag with just the command. Scoped conversion retains the original
depth, item and byte charges. Before staging a scoped callback, the worker
counts the compact JSON bytes of the client number or null, permission ID or
null and command, plus 71 bytes. With an attachment it also counts the encoded
generation and uses 85 bytes of overhead. Both that total and the actual
payload must fit 96 MiB, excluding the four-byte header. Inbound actor entry
uses the private request prelude described above (#608).

**Decision**: the acting-client invariants of
`yinz-plugin-host/src/steel/CLAUDE.md` apply to every runner unchanged:

- A host call acts for the client the call names, or for the client a deferred
  continuation retained. It never acts for the instance's map owner.
- A shared plugin has one instance for the session, but each command and each
  deferred continuation keeps the client that caused it.
- Parent and worker instances share one permission coordinator. Only its queue
  head reaches the host, later requests include earlier grants, and a private
  completion resolves the requesting work exactly once.

For public v1, Initialize, private Bind, Describe, DescribeNames and Eval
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

*Today* the private Steel protocol returns a `LifecycleResult` for each successful
lifecycle operation (#392). It carries `render_requested` and the SDK's actual
`loaded` state. The three named-worker callbacks added in #393 return only
`busy`, leaving the other fields at their defaults. A bound worker's `Tick`
and `PermissionResult` retain their existing fields and also return `busy`.
Worker terminals always include `busy`, including false. Parent terminals omit it. Only `UnloadStatus` adds `unloaded`. Only
`Render` adds frame text, which may be empty. Each operation returns its
own captures (#395).
A typical host callback takes one round trip including actor entry (#608).
The host combines redraw requests across a compound delivery and publishes
the final load state to the registered web
parent generation after processing both captures. An ordinary permission update
precedes its private answers. A tick delivers pending answers before polling.

The same-build Steel transport limits each encoded JSON payload to 96 MiB,
excluding the four-byte length header. Private tags keep existing
inputs and frames within that limit. These encodings are internal to Steel
and do not specify the v1 protocol.

- `Load` and `Ldr1` encode `initial_render` false and true respectively. Both
  wrap the unmodified configuration with 18 bytes of overhead. The separate
  `Describe { configuration }` uses the tag `DescribePaneV1` to preserve the
  former pane query's 46 bytes of overhead. `DescribeNames` takes no arguments.
- `Rld0` and `Rld1` encode `loaded` false and true respectively. Both wrap
  the standalone frame with 31 bytes of overhead beyond its escaped contents.
  Compact and prefixed results retain the same loaded bit and admission limit.
  `render_requested` and `busy` are implicitly false and unload status is absent.
- `BindWorker` uses the tag `BindNamedSteelWorkerToHandler` (43 bytes of
  overhead). `WorkerMessage` carries `name` and `payload` (47 bytes).
  `WorkerEvent` uses `DeliverEventToNamedSteelWorker` (44 bytes). Each
  overhead excludes the encoded argument values and matches the original
  `Invoke` request.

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
| Steel-extension queries for worker names and pane declaration | Refused | None | **Decision** |

A refused host call returns an error `HostReply` with a diagnostic, and the call
that made it fails. In v1 worker binding happens in `Initialize` (#397).
Steel rejects disabled guest calls locally, so Scheme can still catch a denial. An actual forbidden HostCall fails the exchange even if the peer sends a success afterward.
Worker startup remains asynchronous.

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
Eval {values}, Pane or Names in Ok, or contains Err with a string.
The optional error_detail distinguishes Entry, EvalLimit, Setup causes
and the strict named limit. EvalLimit requires the exact Err string
`result exceeds worker transport limit: serialize Steel worker frame: Steel worker frame exceeds 96 MiB`
during Eval or module evaluation. Failed initialization, including binding,
ends the session after the terminal is flushed. A web edit carries written, keep and suffix
(Replace or Unchanged). An Unchanged render omits only that recipient's
asset. Frame with an empty string sends an explicit empty asset.

For Steel, Describe with configuration runs only for a scanned declaration. Compare
the evaluated pane before the separate DescribeNames. Validate the full
raw roster before scheduling one worker per distinct exact name in first
occurrence order. Steel worker startup remains asynchronous. The first targeted
CLI stream owns a configured REPL through ordinary Pipe refusal and replay.
Eval and Close are reserved independently of Pipe. Only the owner may close.

The scripted v1_runner speaks public frames using the protocol crate alone.
The separate sdk_runner exercises the same supervisor with an ordinary
Rust Plugin and the SDK's descriptor handoff. Both peers are test-only.
The confined steel_history example retains retired byte transcripts and
the explicit reduced profile. Production coverage uses the separately
retained yinz executable. These test endpoints are excluded from release builds.

## Lifecycle operations

These are the operations of a parent-role runner. "Replaces" names today's Steel
mechanism.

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
  `width` and `truncate` helpers measure whole grapheme clusters. Steel keeps
  its whole-string width and character-based prefix fitting.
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

For the pure Scheme naming and edit helpers, disable the authoring crate's
default features in your dependency declaration. The default `worker` feature
brings in `yinz-runtime` and supports the worker-backed APIs.

```toml
[dependencies.yinz-plugin-authoring]
path = "../yinz/yinz-plugin-authoring"
default-features = false
```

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

*Today* Steel's `Render` drains continuations and returns the accepted frame.
If a deferred frame settles during that drain, the SDK leaves its dirty bit
set for the next existing poll. Retiring another attachment leaves that bit
alone. Palette and web delivery report redraw through the callback's
`render_requested` independently of palette replies and HTTP responses.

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

*Today* the private Steel migration adds no periodic trigger. The session
REPL also uses the typed `Tick` for its existing post-evaluation poll, even
when evaluation fails. The v1 `eval` extension remains separate.

**Open**: recipient validity of deferred frames (validity per recipient,
printed-frame ownership, release of retired captures, retired worker render
replies) is the subject of pending Steel issues #40 to #44. This document fixes
only the per-client, per-size, retire-releases rule above. Default: today's
Steel behaviour; settled by #40 to #44, and this section follows them.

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

**Decision**: worker names come from the manifest `workers` list for non-Steel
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

Steel plugins declare workers in source. After Eval, the host queries the
same supervised parent in two stages with host commands disabled.
When a scan exists, `Describe` calls `yinz-pane-declared?` to seal the declaration.
The host publishes display then diagnostics under the source identity and
compares the result with the scan. Only a match or an absent scan permits
`DescribeNames` to call `yinz-worker-names`. Each stage has its own `Call` port
budgets and 30-second guest deadline starting before encoding. Synchronous
publication and comparison between calls consume neither budget. Each full
bridge value must pass standalone admission before the parent decodes the
boolean or list locally. Type failures retain their captures and cause, even
when the diagnostic would exceed a frame. The host checks the entire list before starting any of the 16 allowed workers. Each name
must contain 1–128 UTF-8 bytes.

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

*Today* the Steel child captures the SDK's active-job binding before guest
definitions can shadow it. It reads that same slot when projecting each
successful worker callback. Only Scheme false means idle. An unrelated
deferred can remain pending. Generic SDK callers can still invoke
`yinz-worker-ready`. The live queue uses the initial busy state returned by Initialize
and subsequent callbacks without a readiness call or extra poll.

Public v1 uses `Message` for the job name and payload and `Event` for a
worker event. The private Steel operations are `WorkerMessage` and
`WorkerEvent`, respectively. Steel delivers the job to the bound handler
and decodes event bytes as in `Update` before dispatching through the
worker SDK alone. After the host processes both captures, a job
settling on an event, tick or private answer releases its reservation and
starts the next queued job on that turn (Q4). Ordinary permission events
cannot consume private answers. Pause waits for the queue to drain.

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

Owners: #393 (Steel workers on typed operations), #420 (manifest workers), #412
(Rust SDK workers).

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
`render`, `pipe`, `palette`, `web`, `workers`, `describe`, `describe-names` and `eval`.

| Capability | Enables | Host behaviour when the runner lacks it | Status |
|---|---|---|---|
| `render` | `render` calls | A plugin that declares a pane fails to load. | **Decision** |
| `pipe` | `pipe` calls | A directed pipe fails with the plugin, runner and missing capability in the diagnostic. Broadcasts skip this recipient and continue, succeeding even if every recipient is skipped. Cached pipes keep their original targeting. | **Implemented** |
| `describe` | Optional pane confirmation for manifest parents | The host uses the manifest alone. | **Implemented** |
| `describe-names` | Optional worker roster confirmation for manifest parents | The host uses the manifest worker list alone. | **Implemented** |
| `palette` | `palette` calls | The host never sends `palette`; the plugin offers no palette entries. | **Decision** |
| `web` | `web` calls | The host never sends `web`; the plugin offers no web routes. | **Decision** |
| `workers` | the `worker {name}` role | A plugin that declares workers fails to load. | **Implemented** |
| `eval` | the Steel-extension `Eval` operation | Not used by the plugin lifecycle. `yinz repl` and tooling require it and refuse a runner without it. | **Decision** |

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
| `steel` | Built in: the server binary's Steel worker mode, as `WorkerRuntime` spawns it today. | **Decision** |
| `exec` | Built in: the manifest `command` is the runner process. | **Decision** |
| configured | Declared by name in a top-level `plugin_runners { ... }` block in config.kdl (Q10). Each entry names a command and its arguments. | **Decision** |

Declare one named child per command in `config.kdl` or a drop-in.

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
| argv | configured runner: its command and arguments, followed by the plugin entry path. `exec`: the manifest command and its arguments. `steel`: the server binary with the worker argument, as today. | **Decision** |
| environment | The server's environment, inherited without clearing, for every kind, as the Steel worker inherits it today. | **Decision** |
| Yinz-specific variables | Ordinary runners receive `YINZ_PLUGIN_ID` and `YINZ_PLUGIN_RUNNER`. Steel inherits even these names unchanged. | **Decision** |
| working directory | `exec` and configured runners use the selected manifest directory, also the base for relative manifest paths. `steel` inherits the server's working directory. | **Decision** |
| stdio | stdin and stdout carry frames; stderr carries diagnostics. | **Decision** |
| descriptors | For `exec` and configured runners the host closes every inherited descriptor above 2 at spawn. Steel closes its own descriptors in the worker. | **Decision** |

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
document plans no sandboxing, trust tiers or confinement for non-Steel runners.

**Decision**: the `steel` runner keeps `confine_process` as a Steel-runner
extension, unchanged. *Today* (`yinz-steel/src/worker/server.rs`) it:

- on Linux, disables core dumps with `PR_SET_DUMPABLE` 0 and closes descriptors
  3 and above with `close_range`; if that syscall fails, for example on kernels
  older than 5.9, it falls back to the close loop below;
- on other platforms, closes descriptors 3 up to `_SC_OPEN_MAX` in a loop;
- sets `RLIMIT_STACK` to 64 MiB and `RLIMIT_CORE` to 0 on every platform;
- sets `RLIMIT_AS` to 1 GiB on every platform except macOS, which rejects the cap
  when existing mappings already exceed it, so Steel has no address-space limit
  on macOS;
- clamps each limit to the existing hard limit.

Owners: #391 (runner transport), #401 (runner handle), #404 (runner registry,
configuration and spawn).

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

**Decision** (Q5): `plugin.kdl` describes non-Steel plugins only. Steel plugins
keep their source declarations and get no manifest.

| Field | Meaning | Status |
|---|---|---|
| `runner` | One nonempty string, either `"exec"` or a configured runner name. Names are case-sensitive. `"steel"` uses a Scheme entry file. | **Decision** |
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
relative path base for non-Steel plugins, including path-based build programs.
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
  containing `plugin.kdl`, selects that manifest. A directory is not a valid
  Scheme entrypoint today, so this adds no ambiguity. `.scm`, `.ss` and `.sld`
  locations keep today's Steel path.
- Git — the alias or descriptor `entrypoint` selects a relative path whose final
  component is `plugin.kdl` inside the pinned repository root, for example
  `entrypoint "plugin.kdl"` or `entrypoint "tools/plugin.kdl"`. This selector
  chooses the manifest. The manifest's own `entrypoint` names the file to launch.
- An unspecified Git entrypoint keeps today's `main.scm` default, applied at
  parse time (`yinz-config/src/kdl/plugin_aliases.rs`, and
  `git_plugin_from_descriptor` in `yinz-plugin-location/src/git_plugin.rs`).
  Existing aliases, their descriptors and plugin identities are unchanged. A
  repository containing both `plugin.kdl` and `main.scm` loads as Steel unless
  the alias names `plugin.kdl`. An explicitly configured entrypoint always wins.
- #405 widens the entrypoint gates (`validate_git_plugin` in
  `yinz-plugin-location/src/git_plugin.rs`, the Git installer's entrypoint
  check, `is_script_plugin`, `PluginConfig::from_run_plugin`) to accept a file
  named exactly `plugin.kdl` alongside Scheme files. It passes #453 the selected
  manifest path with its final component intact and the pinned Git root
  separately. The Scheme install helper canonicalizes the entire entrypoint
  path today. The manifest reader needs the selected final component to apply
  its file-opening policy.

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

Use this worktree's own real `target/` directory. For initial setup or
if `target/debug/yinz` is missing, run the
[guarded build](#verifying-steel-after-ready) example with `--exec-xtask`
from the worktree root. It checks locked offline metadata and both IPC
contracts before starting xtask. If a check fails, stop without
regenerating files.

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
subprocess.run([sys.executable,"-I","yinz-steel/src/unit/check_worker_native.py","--freshness-only"],check=True)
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

**Decision** (Q7): a non-Steel plugin declares its permissions in the manifest
and receives exactly that set at load, without a prompt. Nothing is written to
permissions.kdl. Runtime requests for subsets, including the empty set,
receive a private Granted result. A request containing any undeclared
permission receives Denied for the entire request. Neither result changes
the original grants, and cached grants never override the manifest.

**Decision**: the host check is unchanged. A command outside the set is refused
by the existing path (`dispatch` → `dispatch_command` →
`check_command_permission` → `run_plugin_command`), which stays the single route
for every runner.

**Decision**: Steel plugins keep today's request and prompt flow.
`permission-result` still delivers the outcome of runtime permission requests
for every runner.

#403 validates the declared permission names, #406 grants the permissions at
load and #407 interprets the separate agent-provider file.

## Inventory of Scheme-specific couplings

Source audit of the #388 “Current state” inventory on local main
`6445399148ef190892bba6d52a8123bdb9129a84`. The historical decision
sections above remain the design record. Here “implemented” means the
host coupling was removed or isolated to the named Steel extension.

Trace `runner.rs` through `RunnerRegistry::resolve` to `PluginProcess` and
`yinz_steel::runner_client::Client`. `worker/client/runner.rs` handles
public v1 alongside verified native Steel. `selected` scopes actors,
`dispose_with_cleanup` restores them per reply, and `Group::ordinary_call`
combines entry with the operation. Steel SDK calls below execute inside
`yinz-steel/src/worker/server.rs`. For manifests compare `manifest.rs`
(`spec`, `grants`, `pane_declared`, `worker_names`) with `steel/preparation.rs`.
Only Steel uses `inspect` in `steel/agent_provider.rs`, `repl_pipe` and
`confine_process`. `yinz-plugin-authoring/src/manifest.rs::require_scheme`
keeps source editing separate.

In `plugin_process/mod.rs`, `dispatch` checks issued actors and
`dispatch_command` calls `decode_command`. Trace `encode_command` through
`validate_command_native_metadata` and the shared `positions.rs` selectors
to `reply_model` and `decode_typed_reply`. In `yinz-plugin-sdk/src`,
`wire.rs` advertises worker discovery, `dispatch.rs` runs hooks and
`testing.rs` drives the same dispatcher. `yinz-tile/Cargo.toml` uses
`yinz-types` and `yinz-errors` without a runtime dependency.

| Coupling | Source | Disposition | Owner | Status |
|---|---|---|---|---|
| `yinz-async-enter` before each host-capable callback | `plugin_process/mod.rs` (`with_runtime`) | Removed: the acting client travels on the call and each `HostCall` | #608 | **Implemented** |
| `yinz-async-enter` for each reply during the unload grace | `plugin_process/mod.rs` (`dispose_with_cleanup`) | Removed: an `update` call carries the reply's acting client | #608 | **Implemented** |
| `yinz-async-retire` for lost recipients and explicit disconnects | Steel worker | `RetireClient` names the client and optional attachment generation | #392 | **Implemented** |
| `yinz-async-poll` on tick | Steel worker | `Tick` | #392 | **Implemented** |
| Post-evaluation poll | `steel/repl.rs` | Steel `evaluate` retains its follow-up Tick behind the REPL boundary. | #392, #397 | **Implemented** for private Steel |
| `yinz-async-unloaded` and `yinz-async-cancel` | Steel worker | `UnloadStatus` and `Cancel` | #392 | **Implemented** |
| `yinz-async-permission` | Steel worker | `PermissionResult` | #392 | **Implemented** |
| `yinz-request-render` after load | Steel worker | `initial_render` arms the next poll | #392 | **Implemented** |
| `Output::Changed` and host read of `%async-loaded` | Steel worker | `LifecycleResult` carries `render_requested` and `loaded` | #392 | **Implemented** |
| `yinz-worker-names` | `steel/workers.rs` | `DescribeNames` for Steel and optional `DescribeNames` confirmation for manifests | #607, #420 | **Implemented** for Steel and manifest runners |
| `yinz-pane-declared?` | `steel/workers.rs` | `Describe` for Steel and manifest `pane` for other runners | #607, #402 | **Implemented** for private Steel |
| `yinz-worker-bind` | Steel SDK | Worker-role Initialize | #393 | **Implemented** for Steel and manifest runners |
| `yinz-worker-event` | Steel SDK | Public v1 `Event`, private Steel `WorkerEvent` | #393 | **Implemented** for Steel and manifest runners |
| `yinz-worker-ready` | Steel SDK | `busy` on the callback result | #393 | **Implemented** for Steel and manifest runners |
| `yinz-worker-message` | Steel SDK | Public v1 `Message`, private Steel `WorkerMessage` | #393 | **Implemented** for Steel and manifest runners |
| `agent-provider` value read | `steel/agent_provider.rs` | Replaced by the manifest's JSON file for other runners; kept for Steel | #407 | **Implemented** |
| Scheme `Eval`, `Value` and `Invoke` operations | `yinz-steel/src/worker/protocol.rs` | Eval is capability-gated. Value and Invoke stay private to Steel | #397, #401 | **Implemented** |
| Steel module and plugin location resolution | `yinz-steel/src/worker/server.rs` | Steel uses `SourceRoot::file` and `with_location` inside the worker without callback messages | #396 | **Implemented** |
| Two round trips (enter, call with captures) | `plugin_process/mod.rs` (`with_runtime`) | Replaced by one `Call` and one `Finished` | #608 | **Implemented** |
| Outbound command context | `plugin_process/mod.rs`, `yinz-steel/src/worker/protocol.rs`, `yinz-steel/src/async.scm` | Separate `HostCall` fields | #394 | **Implemented** |
| Plugin instance lifetime | `yinz-plugin-host/src/plugin_process` | `PluginProcess` owns each parent and named worker | #401 | **Implemented** |
| Command decoder and compact command byte positions | `yinz-plugin-protocol/src/command.rs`, `positions.rs` | Shared by host decoding and Steel command conversion and mock capture | #390 | **Implemented** |
| Event and synchronous-reply byte positions | `yinz-plugin-protocol/src/positions.rs`, `event.rs`, `reply.rs` | Shared by the live host writers, Rust readers and Steel conversion | #456 | **Implemented** |
| Typed command native metadata validation | `yinz-plugin-protocol/src/command_validation.rs` | Reject native metadata that the command wire would discard before the encoder stages or serializes the command | #503 | **Implemented** |
| Typed command encoding | `yinz-plugin-protocol/src/encode.rs` | Encode an owned bare command for the matching decoder using shared byte positions | #458 | **Implemented** |
| Typed synchronous success models and SDK codec | `yinz-plugin-protocol/src/reply_models.rs`, `reply.rs` | Select and project bare successes for every command | #398 | **Implemented** |
| Production typed replies | `yinz-plugin-host/src/response.rs`, `yinz_exports.rs` | Check granted results and preserve the decoded Rust API and Steel wire | #516 | **Implemented** |
| PLUGIN_PROTOCOL.md reference | `docs/PLUGIN_PROTOCOL.md` | #400 generates its `CommandArgs`, `EventPayloads` and `CommandReplies` tables from the typed schema (Q9) | #399, #400 | **Implemented** |
| Pre-load pane scan | `runner.rs`, `steel/preparation.rs`, `yinz-steel/src/manifest.rs` | Steel prepares the entry and declaration before enqueue and confirms the scan after Initialize. Manifest parents use the same ledger and confirm only when advertising describe. | #402, #406 | **Implemented** |
| Worker names read after evaluation | `steel/workers.rs` | Steel `DescribeNames` after pane comparison or without a scan, optional `DescribeNames` confirmation for manifests | #607, #420 | **Implemented** for Steel and manifest runners |
| Agent provider read through the compilation worker | `yinz-plugin-authoring` | Kept for Steel; the manifest's JSON file for other runners | #407 | **Implemented** |
| Extension gates: `PluginConfig::from_run_plugin`, `is_script_plugin`, `main.scm` defaults | `yinz-config/src/plugins.rs`, `yinz-plugin-authoring/src/authoring.rs`, `yinz-layout-types/src/plugins.rs` | `select_in` recognizes manifests. `is_script_plugin` still selects only `PluginEntry::Steel`. Git defaults to `main.scm` | #405, #414 | **Implemented** |
| `yinz-tile` depends on `yinz-runtime` | `yinz-tile` | Removed before the Rust SDK shipped | #409, #206 | **Implemented** |
| Rust SDK distribution | `yinz-plugin-sdk` | Local path or Git revision containing the SDK | #410 | **Implemented** |
| 80 native bindings, `yinz-ui-call`, `yinz-ui-pure` | `yinz-steel/src/ui/` | Steel-only bindings. Rust uses `yinz_plugin_sdk::ui` | #419 | **Implemented** |
| Compilation-worker tooling (`yinz plugins check`, `format`, `write`, `edit`) | `yinz-plugin-authoring` | Kept as a Steel-runner extension; manifest check and listing for other runners | #414 | **Implemented** |
| `.test.scm` unit tests | Steel test runner | Steel-only. Rust plugins use `testing::Harness` for hooks and deferred work | #410, #411 | **Implemented** |
| `.integration.test.scm` session tests | Steel test runner | [Scheme suites for Steel and local manifest plugins](PLUGIN_TESTING.md#testing-non-steel-plugins) | #416 | **Implemented** |
| `yinz repl` | `steel/repl.rs`, CLI | Eval is capability-gated. Value and Invoke stay private to Steel | #397, #401 | **Implemented** |
| `confine_process` | `yinz-steel/src/worker/server.rs` | Kept as a Steel-runner extension; host descriptor closing at spawn for other runners | #404 | **Implemented** |
