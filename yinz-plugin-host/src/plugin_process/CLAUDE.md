# Plugin supervision

## Rules for every runner

Host command checks, actor identity, generation and mailbox routing, pinned
execution, bounded frames and deadlines, interrupt and group reaping, pane
publication, rendering and retirement below apply to every runner. Check actual
supervisor retirement before attempting either BeforeClose or Unload.
Manifest parents use the prepared manifest and fixed grants, including an
empty set. Complete permission requests privately through the FIFO without
prompting or updating the cache. Only an advertised describe confirms the
effective pane. Skip unsupported broadcast pipes and diagnose directed ones.

Manifest workers use the prepared roster and share fixed grants with their parent.
After pane confirmation, an advertised describe-names must confirm the full
roster before launch. Require workers on the parent and every child Ready for
a nonempty list before parent Load. Later failures retire only that worker.
External runners are trusted programs.

## Host authority

All guest host commands must pass through `yinz_exports::run_plugin_command` and its permission checks. Resolve permission requests privately for the requesting instance.

The plugin environment supplies the acting client. Shared plugins have one
instance for the session, but commands and deferred continuations retain the
client that caused them. Never use the instance's map owner as the acting client.
Server metadata is supplied by the host before initialization and cannot be
replaced through guest configuration.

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

A detach runs the same two hooks for each instance of the client that left, under
that client as actor. Keep "the client has left" apart from "the process is
disposed": `is_disposed` is true from the departure on, so lookups, events and
rendering take the instance for gone, while `closing` lets cleanup still call it.
A loaded parent's running call gets `UNLOAD_GRACE` (three seconds), counted from
the later of the call's start and the departure, and so does `BeforeClose`. The
watcher keeps that time per instance, because `cancel` is shared by all clients
of the plugin and `client_cancel` by all plugins of the client. An instance that
is still loading, and every worker, is interrupted at once. `cancel` (shutdown or
an expired unload) interrupts at once in every state. Detaching and attaching
only queue work, but plugins pinned to the same thread wait for a call that loops.

Each named worker has its own persistent process and state. Its queue waits for a
deferred job to finish before starting the next job. One rejected job is logged
without dropping later jobs. Parent disposal cancels and joins every worker before
replacement. Worker replies and timers carry the worker's generation.

## Events, rendering, and diagnostics

Decode compact binary markers only at typed byte positions. Keep ordinary
JSON objects with the same key unchanged. Preserve canonical pane IDs.
Skip and log an event that cannot be encoded or does not fit in a frame. It must
not retire the runner or lose the permission results that came with it.
Keep bounded stderr separate from frames and retain source identity for logs.
