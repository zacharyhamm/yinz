# Sessions, sharing and recovery

[All features](README.md) · [Remote work](remote.md) · [Native windows](terminal.md)

## Start and return

Outside Yinz, run `yinz` for a new session or `yinz attach --create work`
to join, restore or create one named `work`. Each attached terminal or
native window is a **client**.

**Detach with `Ctrl+o`, `d` to keep programs running.** Quitting with
`Ctrl+q` ends the session if you're the last interactive client.

| Command | What it does |
| --- | --- |
| `yinz list-sessions` | List responding sessions first, then any Yinz couldn't reach. |
| `yinz attach work` | Rejoin `work` or restore its saved layout. |
| `yinz attach` | Join the only running local session. With several sessions or remembered SSH hosts, choose from a list. |
| `yinz attach --index 0` | Join the first responding local session in the default listing. Indices can change. |
| `yinz terminal work` | Open `work` in a native window. Closing the window detaches it. |

For [unattended jobs](automation.md), `yinz attach --create-background builds`
starts a session without opening a client. Address it by name with commands
like `yinz --session builds action list-tabs --json`.

## Switch sessions or find a pane

Click the host name in the tab bar or choose **Switch session…** in the
palette (`Ctrl+Alt+p`). Pick a running or saved local session or a live
session on a [remembered SSH host](remote.md#find-create-and-switch-sessions).
**Find pane…** and **Find tab…** search running sessions on this host by name.

### Bookmark a session in a native window

Press `Ctrl+Shift+1` to return to the local session, even from SSH.
The window starts the session if needed. Bookmark 1 is reserved.

Toggle a bookmark for another session with `Ctrl+Shift+B`. Jump to a
running session with `Ctrl+Shift+2` through `Ctrl+Shift+9`.
Use **Switch session…** for saved sessions and **Manage session bookmarks…**
to assign, renumber or clear these shortcuts.

Windows sharing a data directory share bookmarks. Visited sessions stay
connected until you close the window or remove the bookmark. If the visible
session disconnects, the window switches to another connected bookmark
when available. See [bookmark storage and cleanup](../native-terminal.md#session-bookmarks-and-switching).

## Work with other clients

Each client can focus different panes and tabs by default. Anyone typing
in the same pane controls the same program. The narrowest and shortest
interactive views determine the tab's size, so a smaller window can
reflow the output.

- To navigate together, set `mirror_session true`.
- To watch without resizing the tab, run `yinz watch work`. Yinz crops
  or pads the view to fit your terminal.
- To see who's connected, run `yinz action list-clients`. The palette's
  **Disconnect other clients** leaves programs running.

### Use a session inside a pane

When Yinz detects a nested session, it can ask where to send input.
Press `Ctrl+o`, then `[` to enter the guest, `]` to return to the host
or `f` to toggle fullscreen on the host.

Set `nested_session_handling` to `"ask"`, `"descend"`, `"fullscreen"` or
`"never"` to choose what happens when you focus the pane. With `"never"`,
you switch manually.

## Move running work

Move panes or tabs between running sessions on one host. Terminal programs
keep running. Plugins restart. **Moving the last pane or tab can end the
source session and remove its saved layout.**

At the destination, choose **Warp pane…** or **Warp tab…** in the palette.
From the source, use one of these commands.

```sh
yinz action warp-pane --to-session research
yinz action warp-tab --to-session research
```

A pane moves with its hidden companions and any stack list it belongs to.
It lands in a new tab unless you add `--focused-tab` or `--floating`.
Look up the new IDs at the destination.
A pane that shows [an app of a window](../native-terminal.md#graphical-apps-of-a-window)
cannot move to another session, nor can its stack or tab.

Yinz warns if graphics, large snapshots or older versions force a
[text-only transfer](../CLI_CAPABILITIES.md#pane-and-tab-transfers).

## Know what survives

Reattach after detaching or closing a native window. Unexpected terminal
closure also detaches by default (`on_force_close`). If the session does not
respond, the client exits after five seconds, or sooner if you `kill` it again
after the first second. After a server crash,
[check for survivors](#reclaim-a-surviving-process) before restoring a layout.

### Restore a saved layout

Yinz saves tabs, panes, directories and commands once a minute by default.
Choose **Save current session** or run `yinz action save-session` to save now.

1. Run `yinz list-sessions --exited` to include saved sessions.
2. Choose **Resurrect session…** in the palette or attach by name with
   `yinz attach work`.
3. Review each command and press `Enter` in its pane to run it again.
   Use `yinz attach --force-run-commands work` only if it's safe to rerun
   every command immediately.

Set `session_serialization false` to disable saving. To include visible
text and up to 500 lines of scrollback, add these settings to
[`config.kdl`](configuration.md#set-up-configuration-files) before startup.

```kdl
serialize_pane_viewport true
scrollback_lines_to_serialize 500
```

Saved text can contain private output. A layout can't restore a program's
memory. To reuse an arrangement in other sessions, see
[Save and reuse layouts](workspace.md#save-and-reuse-layouts).

### Reclaim a surviving process

With `detachable_panes` enabled (the default), a supervisor can keep a
pane's program running after a server crash. **Check for survivors before
rerunning a job or killing the old session.**

```sh
yinz pty-host list
yinz pty-host adopt --session work ID
```

Use a running session and the listed supervisor ID or a unique prefix.
Adoption opens a new tab unless you add `--focused-tab` or `--floating`.
For [remote panes](../REMOTE_SESSIONS.md#remote-panes-after-a-lost-connection),
use `--host HOST` on both commands and supply the full remote token.

**Kill session…** (`yinz kill-session NAME`) can terminate surviving
processes too. **Delete saved session…** (`yinz delete-session NAME`)
removes saved state. Adding `--force` can kill a running session first.

## Update while programs run

- Run `yinz update` to update the installation and bundled web files.
  Existing sessions keep their running version.
- Choose **Update Yinz…** in the Sessions palette to update a running
  server and participating clients together. Keep working during
  preparation. **Stop typing when the session announces the handoff.**
  Yinz discards input during that pause. Native windows restart in place.
  Check **Yinz update status** and session notifications for progress.

Both use stable releases by default. Use `yinz update --prerelease` or
**Update Yinz including prereleases…** to include prereleases just this
once. Eligible Linux development setups can also
[update from a clean local main](../SOURCE_UPDATES.md).

For an interrupted installation, run `yinz update --recover` with the
original data directory. For an interrupted live update, follow the
[session recovery instructions](../SOURCE_UPDATES.md#recover-an-interrupted-update)
on the server host with the original session name before killing anything.
