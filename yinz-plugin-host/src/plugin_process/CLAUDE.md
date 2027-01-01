# Plugin supervision

See the [runner contract](../../../docs/PLUGIN_RUNNERS.md) for wire details,
capabilities and limits. Apply supervision and permission checks to every runner.

## Host authority

The host supplies server metadata before initialization. Route guest commands
through `dispatch_scoped` to preserve the initiating client across commands
and callbacks, even on shared instances. Never substitute the instance's
map owner.

`dispatch_scoped` calls `dispatch_command`, which routes
`RequestPluginPermissions` to the coordinator shared by the parent and its
workers. It passes other commands to `yinz_exports::run_guest_command`.
`yinz_exports::run_plugin_command` is test-only.

Manifest parents and workers share the prepared manifest's fixed grants,
including an empty set. Complete requests privately in FIFO order without
a prompt or cache write. Confirm the effective pane and full worker roster
only when the parent advertises `describe` and `describe-names` respectively.
For a nonempty roster require `workers` in the parent and every child's
Ready before parent Load. Later worker failures retire only that worker.
Skip unsupported broadcast pipes and diagnose directed ones.

## Delivery

- Pin each instance to its executor. Thread-local `RUNTIMES` uses generation
  keys. Each worker has its own generation. Preserve it on replies, ticks,
  watches, pane output and queued jobs so replacements cannot receive stale
  work. Release pipes by registered instance ID across map rekeys.
- Create the mailbox before initialization. Record tagged replies before
  notification. The executor claims each once. A claim stays consumed even
  if delivery is filtered. Untagged events have no claim.
- Live parents check generation and client eligibility before claiming,
  then subscriptions, availability, attachment and permissions. Permission
  results bypass subscriptions. Cached replay checks mapping and availability
  first, then separates workers and claims eligible parent replies.
- Workers claim on their own thread after disposal and cancellation checks,
  before attachment and permission filters. Skip the parent subscription
  gate. Serialize jobs through deferred completion. Log rejection and keep
  later jobs.
- Decode compact markers only at typed byte positions. Preserve other JSON
  and canonical pane IDs. Log and skip unencodable or oversized events
  without losing accompanying permission results or retiring the runner.
  Bound stderr, separate it from frames and retain source identity in logs.

## Retirement

Check actual supervisor retirement before `BeforeClose` and `unload`. Skip
guest cleanup after interruption or failure. On reload, run each hook once,
clear registrations and join workers before loading the replacement.

On detach, `is_disposed` hides the departed client's instance immediately.
`closing` still allows cleanup under that client. For a loaded parent,
allow an in-flight call and `BeforeClose` each three seconds from the later
of call start and departure. Track grace per instance because `cancel` and
`client_cancel` are shared. Interrupt loading parents and workers immediately.
Shutdown cancellation or expired grace interrupts any state.

Stop ordinary delivery during cleanup. Allow two seconds for unload, status
polls and cancel. Drain unclaimed replies in routing order under their own
actors and restore the unload actor for cancel. Interrupt on expiry. Keep
background jobs alive during shutdown until plugins finish or the session
deadline expires. Remove the mailbox on failed initialization or disposal.
