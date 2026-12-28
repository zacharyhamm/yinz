# Notifications

```sh
yinz action notify --pane-id terminal_7 -- "Plan approval needed"
```

Omit `--pane-id` to use the calling pane. A bare terminal number also
works. Sending waits for delivery or suppression and leaves focus alone.

See [notification history and shortcuts](features/configuration.md#act-on-notifications-and-return-to-work)
to jump to a sender or [remap the return key](features/configuration.md#change-a-shortcut).
Each activation that moves focus replaces the saved return pane. If a
layout is loading or the pane is hidden, retry once the pane is available.

Leave Locked, Select, Notifications and rename modes before returning.
In a nested session, switch back to host input first. Presets use the
secondary modifier plus `u`. With Unlock First and default modifiers,
press `Ctrl+g` before `Alt+u`.

## Policy plugins

[Stage the Rust example](PLUGINS.md#rust-manifest-examples) and bind
one policy in the session configuration.

```kdl
hooks {
    notification "file:/absolute/path/to/notification-policy/plugin.kdl"
}
```

Yinz loads one shared headless instance on first attachment and keeps
it while detached. Only that instance can resolve requests. Subscribe
to `NotificationRequested` and reply with
`PluginCommand::ResolveNotification { id, decision }`.

| Decision | Effect |
| --- | --- |
| `Pass` | Use the original notification. |
| `Suppress` | Keep it in history without visible delivery. |
| `Replace` | Override any of `title`, `body` and `delivery` (`Toast`, `Desktop` or `Both`). |

The policy has one second to respond after receipt. Loading or busy
policies can delay dispatch up to 15 seconds. Timeout, failure, reload,
removal, overflow and oversized replacements deliver the original with
a fallback reason. Outcomes commit in arrival order. The policy's own
notifications bypass interception.

With `ReadApplicationState`, observers can subscribe to
`NotificationReceived` for the original and `NotificationResolved` for
the outcome. Check pane and plugin IDs to avoid reacting to your own
notifications. `ListNotifications` returns history oldest first, including
desktop and suppressed entries. Activation retains the origin and plugin
callback without undoing suppression.

See the [policy implementation](../example-plugins/rust-plugin-examples/src/bin/notification-policy.rs)
and [event and decision fields](../yinz-plugin-types/src/notifications.rs).

## Delivery

- Desktop delivery follows each client's `host_notification_protocol`.
  With an enabled native window, Yinz also shows a session toast and
  requests desktop attention if unfocused. A background bookmark only
  requests attention. Setting the protocol to `"off"` disables both
  effects. A native window cannot answer OSC 99 queries.
- Detached sessions retain history without replaying on reattachment.
  Before the first client arrives, the server holds toasts for that
  client. A first native window also shows desktop arrivals within
  `notification_timeout`.
- A tracked Claude pane's idle reminder is suppressed before policy
  dispatch. History records `claude_idle_reminder`. Permission requests
  still pass through the policy. Agent detection uses original content.
- With a policy, OSC 99 display chunks wait for the decision. Queries,
  alive and close requests pass through. Close cancels pending display.
  Raw assemblies are limited to 64 KiB, pending work to 256 notifications
  and 16 MiB per session. Overflow forwards the original chunks.
- [Web push](WEB.md#push-notifications-on-iphone-and-ipad) follows the
  final policy outcome, including for detached sessions.
