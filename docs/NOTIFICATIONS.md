# Notification subscriptions and policies

`yinz action notify --pane-id terminal_7 -- "Plan approval needed"` associates
an in-app notification with that terminal pane. Activating the toast or its
history entry focuses the pane, including across tabs. Omit `--pane-id` to use
the calling pane; bare terminal numbers are also accepted. Sending a notification
does not move focus.

The command returns once the notification is delivered or suppressed. If a policy
plugin is assigned, as described below, that is when it has decided or its time is up.

Click a toast, press Enter on its history entry, or press **Alt+a** to
activate the latest pending notification. When activation changes your focused
pane, press **Alt+u** to return to the pane you were using immediately before
activation, even if it has moved to another tab. Ordinary navigation and
repeated returns keep that pane saved until another activation moves your focus.
If it has closed, your focus stays where it is. When Yinz shows “Layout loading.
Try the return shortcut again.”, press the shortcut again after the layout
finishes. You can also retry when a temporarily hidden or unselectable pane
becomes available.

The default return shortcut is available outside Locked, Select,
Notifications, RenameTab and RenamePane modes. Press Esc to leave the
notification browser first. Finish or cancel a rename before returning.
If your input is routed into a nested session, return to host input before
using the host's shortcut. Yinz uses **Alt+u** for this action in Normal mode,
where it takes precedence over Readline's uppercase-word shortcut. To use
**Alt+u** in your shell, unbind it in your KDL keybinds. You can bind
`ReturnFromNotification` to another key in the same block.

```kdl
keybinds {
    unbind "Alt u"
    normal {
        bind "Alt z" { ReturnFromNotification; }
    }
}
```

Presets with a secondary modifier bind that modifier plus **u**. For example,
if your secondary modifier is Ctrl, use `unbind "Ctrl u"` in the remap.
In the Unlock First preset, pressing Enter on a history entry or leaving
history with Esc takes you to Locked mode. Press your primary modifier plus
**g** to enter Normal, then your secondary modifier plus **u** to return
to the saved pane. With the default modifiers, that's **Ctrl+g**, then **Alt+u**.

[Stage the example](PLUGINS.md#rust-manifest-examples) and bind one policy plugin in your session configuration:

```kdl
hooks {
    notification "file:/absolute/path/to/notification-policy/plugin.kdl"
}
```

The binding authorizes decisions. Yinz loads one shared headless instance on the
first client attachment and retains it while all clients are detached. See
[the Rust policy](../example-plugins/rust-plugin-examples/src/bin/notification-policy.rs) for a policy
that rewrites build messages, sends them to both channels, suppresses debug
messages, and redirects desktop notifications to toasts.

Subscribe to `NotificationRequested` in the policy. Reply with
`(yinz-command (hash "ResolveNotification" (hash "id" id "decision" decision)))`.
Decisions are `"Pass"`, `"Suppress"`, or a `"Replace"` hash with optional
`"title"`, `"body"`, and `"delivery"` fields. Omitted fields retain
the original values. Delivery is `"Toast"`, `"Desktop"`, or `"Both"`.
Only the assigned policy instance may resolve a request. The policy has one
second to decide once it receives a request; a request waits up to 15 seconds
for a policy that is still loading or busy. Failure, reload, removal, timeout,
and buffer overflow deliver the original content and record a fallback reason.
Oversized replacements also fall back. Input and rendering continue while the
policy works. Outcomes commit in arrival order.

Other plugins can subscribe to `NotificationReceived` and
`NotificationResolved` with `ReadApplicationState`. The first carries the
original notification; the second carries `original`, final `title` and `body`,
`delivery`, `suppressed`, and `fallback_reason`. Arrivals include a session-local
`id`, `received_at_unix_ms`, `source` (`Toast`, `Osc9`, `Osc99`, `Osc777`),
`pane_id`, `plugin_id`, original title/body, and original delivery. Origin fields
are null when unavailable. Notifications emitted by the policy itself bypass
interception while remaining observable. Observers should use origin metadata
to avoid reacting to their own notifications.

`ListNotifications` returns a bare list in oldest-first order. Current entries
always include `id`, `message`, `received_at_unix_ms`, and `outcome`. The
outcome is explicit null or the full resolution, including original metadata.
The typed reader accepts historical three-key entries and defaults their
outcome to none. History includes
desktop and suppressed notifications; `message` joins final title and body with
`": "`. Both notification browsers show the source and suppression status.
History activation preserves the originating pane and plugin callback. Suppressed
notifications remain suppressed when activated.

Desktop delivery respects each client's host notification protocol. A native
window shows no system notifications. While one is attached, a notification with
desktop delivery is also shown as a toast, and a window without focus asks the
desktop for attention. Neither happens with `host_notification_protocol "off"`.
Toasts belong to the session, so a terminal attached beside the window shows the
toast in addition to its host notification, as with `both`. The recorded delivery
stays `desktop`. A window cannot answer OSC 99 requests and is not sent them.

A window that shows another session and keeps this one as a live bookmark brings
up no toast. It only asks for attention, and only without focus. If no other client
is attached, the text is then only in the history.

Rewritten text is sanitized before rendering or escape encoding. OSC 99 display chunks
are held until completion and decision so suppression hides every chunk. Pass
preserves the retained escapes and existing pane ID namespace. Rewriting keeps
application IDs, activation-report intent, and protocol metadata. Query, alive,
and close requests pass through; close cancels matching pending display work.
The grid retains its 256 tracked IDs per pane. Raw buffering is capped at 64 KiB
per assembly; pending work is capped at 256 notifications and 16 MiB per session.
Overflow forwards original chunks and bypasses interception for the rest of
that assembly.

Claude Code's own idle reminder, "Claude is waiting for your input", is
suppressed before the policy sees it when it comes from a pane Yinz tracks as a
Claude agent. It still arrives as `NotificationReceived` and is recorded in
history with fallback reason `claude_idle_reminder`. It is never shown as a
toast, sent to the host terminal, or pushed to a phone. If OSC 99 chunks reached
the host before the reminder was recognized, which happens when no policy is
bound or its assembly bypassed the policy, Yinz withholds the completing chunk
and sends the host a close for that ID. Claude's trailing empty OSC 99 chunk
is forwarded unchanged and shows nothing, because the close already dropped
the host's unfinished title. Claude's other notifications,
such as permission requests, are unchanged.

Detached sessions record and publish outcomes without replaying visible delivery
on reattachment. A session that has had no client since its server started holds
notifications for the first one. That client is shown all toasts from before it. A
native window is also shown the notifications with desktop delivery that arrived
within the last `notification_timeout` seconds. In an update, the update's own
connection is the first client of the new server, so what arrives before the others
return is only recorded. Agent-state detection uses original content. Plain BEL
events and editing click targets are outside this policy.
