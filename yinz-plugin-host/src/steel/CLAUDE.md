# Steel plugins

Steel plugins are Scheme modules executed by `yinz-steel`. The user guides are
`docs/PLUGINS.md`, `docs/PLUGIN_SDK.md`, and `docs/PLUGIN_TESTING.md`.

This directory builds the Steel `RunnerSpec` and owns Scheme source preparation,
discovery, the reserved REPL pipe, authoring and provider inspection. The source loader resolves Steel through the session runner registry.
Ordinary registry inputs use public v1 and have no Steel image or reserved pipe. See [plugin_process](../plugin_process/mod.rs) for
process lifetime, actor scopes and delivery and [the worker loop](../plugin_process/workers.rs)
for named jobs. The engine and guest SDK
live in `yinz-steel/src`; builtin source assets live in
`yinz-steel-builtins/assets/plugins`.

`PluginProcess` uses `yinz_steel::runner_client::Client` for the selected
`RunnerSpec`, including external executables. The client lives in
`yinz-steel/src/worker/client/runner.rs` and uses `yinz-plugin-protocol` for
public v1. Keep verified native Steel negotiation, actor preludes and
Scheme evaluation inside the Steel implementation.

## Rules for every runner

Host command checks, actor identity, generation and mailbox routing, pinned
execution, bounded frames and deadlines, interrupt and group reaping, pane
publication, rendering and retirement below apply to every runner. Check actual
supervisor retirement before attempting either BeforeClose or Unload.
Manifest parents use the prepared manifest and fixed grants, including an
empty set. Complete permission requests privately through the FIFO without
prompting or updating the cache. Only an advertised describe confirms the
effective pane. Skip unsupported broadcast pipes and diagnose directed ones.

Scheme scanning, source guards, confinement, the prompt and grant cache,
source-based worker discovery, native compatibility and REPL extensions are Steel-specific.
Manifest workers use the prepared roster and share fixed grants with their parent.
After pane confirmation, an advertised describe-names must confirm the full
roster before launch. Require workers on the parent and every child Ready for
a nonempty list before parent Load. Later failures retire only that worker.
External runners are trusted programs.

## Host authority

All guest host commands must pass through `yinz_exports::run_plugin_command` and
its permission checks. SDK helpers compose those commands in Scheme. Native
bindings can implement pure model transformations, text processing, or local UI
state; they must not provide another route to files, processes, or the network.
Keep command and response coverage when adding a command.

`dispatch` rejects a command before execution when its permission is absent.
An unanswered permission request must produce a different diagnostic from a
permission that was never requested. Parent and worker instances share one
permission coordinator. Only its queue head reaches the host, and later requests
include earlier grants because the host replaces the permission set. A private
completion resolves the requesting deferred exactly once. Ordinary
`PermissionRequestResult` observers cannot consume that completion.

The plugin environment supplies the acting client. Shared plugins have one
instance for the session, but commands and deferred continuations retain the
client that caused them. Never use the instance's map owner as the acting client.
Server metadata is supplied by the host before initialization and cannot be
replaced through guest configuration.

## Process and source confinement

Live Steel plugins and named workers run in separate supervised processes, using
`yinz_steel::runner_client::Client` with a Steel worker in each. Only the retained
verified executable may offer native compatibility in production. A path or an
explicit worker override uses public v1. Do not replace this with the in-process
`Runtime`: native parsing, macro expansion, or allocation can outlive a bytecode
interrupt. The process boundary provides memory limits, deadlines, interruption,
and reaping. A failed or interrupted worker cannot be reused. Replies, source
files, logs, and rendered output have separate size limits.

The sandbox exposes only approved Steel modules and functions. Do not restore
filesystem, dynamic library, environment, subprocess, or network primitives.
Inherited descriptors are closed in the worker before guest evaluation. Host
callbacks remain on the plugin's pinned executor thread.

A `SourceRoot` resolves explicit relative Scheme imports inside the canonical
entrypoint directory or pinned repository root. Symlink escapes, special files,
and unbounded dependency graphs are refused. Builtin imports resolve inside the installed `plugins/builtins/` directory, with
no fallback to another data directory. Loading, checking, and
provider inspection must use the same source resolver. Preserve source filenames
and line numbers through deferred failures.

The bridge asks the runner to prepare the entry before scheduling a load.
Steel scans it in-process with `yinz_steel::manifest::readable_pane_declaration`.
The scan uses its own reader. Steel's lexer interns every literal into
process-global tables that are never freed and is superlinear on some
literals. Keep the scan linear, non-interning and free of
`steel` imports outside its tests. Source it cannot read reports no declaration
error, so evaluation reports the real error. An unknown declaration keeps
a reload's slot and gives a new launch a provisional pane. Never compare a
complete-prefix guess from `pane_declaration` during live preparation.
A ticket shares the scanned entry and publication lock across initial clients.
A later attachment reads again and checks the effective declaration when the
ledger has a scan.

Module initialization has no host-command authority. Provider inspection runs in
a bounded compilation worker, reads the `agent-provider` descriptor, validates
it, and never calls `load`.

## Lifetime and delivery

An instance belongs to one executor thread. `RUNTIMES` is thread-local and keyed
by generation; `PluginProcess::with_runtime` rejects execution on another thread.

A generation identifies one incarnation, including its workers. Replies, ticks,
data watches, pane output, and queued jobs must keep that identity so stale work
cannot reach a replacement. A registered instance ID additionally identifies pipe
ownership across map rekeys. Retiring one instance must release only its own pipe
registrations.

The reply mailbox exists before initialization and survives until final disposal.
The bus records each tagged reply before sending its notification. The owning
executor claims it once. Live parent delivery checks generation and client
eligibility (owner or shared) and claims while collecting the batch, before the
subscription filter and later availability, attachment and permission checks.
Permission results bypass the subscription filter. Cached replay first checks
that the instance is still mapped and available, routes workers separately,
then checks the parent client and generation and claims before filtering.
A worker claims on its own thread after disposal and cancellation checks, before
checking attachments for modifiers and permission results and before checking
event permissions. It has no parent subscription gate. A filtered claim stays
consumed. Untagged events have no claim. If cleanup already took a reply the
ordinary delivery skips it.
Cleanup stops ordinary delivery, drains unclaimed replies in routing order, and
preserves each acting client. Failed initialization and final disposal remove the
mailbox.

Reload calls `BeforeClose`, runs the optional `unload` hook once, clears old
registrations, and then loads the replacement. An in-flight call gets the bridge's three-second
grace before interruption. Failed or interrupted instances skip guest cleanup.
Guest cleanup has a separate two-second deadline. After unload, poll status,
deliver pending replies under their original actors and restore the unload
actor for cancel when finished. Interrupt on expiry.
Shutdown keeps background jobs available
until plugins finish so cleanup can await command results. No hook is guaranteed
after a crash or after the session shutdown deadline.

Each named worker has its own persistent process and state. Its queue waits for a
deferred job to finish before starting the next job. One rejected job is logged
without dropping later jobs. Parent disposal cancels and joins every worker before
replacement. Worker replies and timers carry the worker's generation.

A plugin's pane follows its declaration. Steel preparation scans the entry source
and records the result in the pane ledger (`plugin_panes.rs`) before the executor
job is queued, so `AddPlugin` precedes anything `load` sends. After evaluation,
`PluginProcess::pane_declared` must agree with a readable scan or the load fails.
Require render for a pane, then validate all worker names before spawning any.
Named workers consume the cached public binding or continue native initialization
only after the module drains and the source guard is released.
`plugin_panes.rs` is the only host owner of `ScreenInstruction::AddPlugin`;
`cargo x lint` enforces it. A headless plugin has no pane record and never renders.

Initial load of a plugin with a pane must schedule a render even when permission prompts cache a resize.
Keep this host behavior separate from the standalone runtime's lifecycle return
values. Batch delivery must retain event order and render once at the end of the
batch when requested.

## Events, rendering, and diagnostics

Events preserve the Rust serde wire shapes: string-keyed hashes for objects,
lists for ordinary arrays and tuples, bytevectors for typed binary fields, and
`json-null` for absent values. Decode compact binary transport markers only at
typed byte positions; ordinary JSON objects with the same key remain unchanged.
Pane render reports
use canonical pane IDs such as `terminal_3`. SDK helpers may add convenience APIs
without changing the raw event contract. Reserved RPC and SDK pipes are consumed
before the user's pipe callback.

`render` can return text or a deferred text result. Plugin output and diagnostic
logs use separate bounded ports. Drain both after execution, including errors,
workers, and REPL evaluations. `yinz-log` must never become visible frame content.
Every diagnostic line retains the plugin's source identity so CLI and host log
queries isolate aliases and repository plugins correctly.

## Authoring and tests

`yinz-plugin-authoring` must remain engine-free. It calls the supervised
compilation-worker protocol for checks, formatting, analysis, and provider
inspection. A syntax check does not execute guest initialization. Semantic and prepare checks use the same confined source graph as loading.
Formatting parses only the named file and never loads or evaluates its imports.

Use `cargo x test` and `cargo x integration-test -j 16`. The canonical commands
build the production worker binary first. Do not rebuild it while session tests
are running. Direct host tests must set `YINZ_COMPILATION_WORKER` to this
worktree's freshly built binary and use sandbox escalation when they create
sockets or the host cache.

`cargo x test` also retains the independent v1 runner for host tests under
`YINZ_TEST_V1_RUNNER`. The moved host tests live in
[plugin_process/unit](../plugin_process/unit/host.rs).

Engine tests cover the SDK and confined worker transport. Host tests cover real
permission dispatch, generations, cancellation, workers, and plugin-thread
routing. Installed `.test.scm` suites use explicit mock replies; unstubbed host
operations fail. Installed `.integration.test.scm` cases own disposable real
sessions and enforce declared grants. Keep timeout, cancellation, cleanup, and
module-boundary tests when changing these paths. Retained reference traces compare
builtin commands and rendered cells against the original implementations.

Wait for observable content or state with `Watched::wait_until`, not render counts
or arbitrary sleeps. Count renders only when a test controls a fixed batch and
explains why scheduling cannot change that count. Treat timeouts and flaky results
as defects that need a cause and a fix.
