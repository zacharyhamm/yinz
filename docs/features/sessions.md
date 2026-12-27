# Sessions, sharing and recovery

[All features](README.md) · [Remote work](remote.md) · [Native windows](terminal.md)

A session owns your tabs and running programs. Each attached terminal or
native window is a **client**. Detach to leave a build running, then
reconnect from the same machine or [another one](remote.md).

## Start and return

Run `yinz` from a shell outside Yinz to start a new session. To use a
specific name, try the command below. It joins or restores `work` if it
exists and creates it otherwise.

```sh
yinz attach --create work
```

**Press `Ctrl+o`, then `d` to detach.** Your programs keep running.
Quitting with `Ctrl+q` ends the session if you're the last interactive client.

| Command | What it does |
| --- | --- |
| `yinz list-sessions` | List responding sessions first, then any Yinz couldn't reach. |
| `yinz attach work` | Rejoin `work` or restore its saved layout. |
| `yinz attach` | Join the only running local session. With several sessions or remembered SSH hosts, choose from a list. |
| `yinz attach --index 0` | Join the first responding local session in the default listing. Indices can change. |
| `yinz terminal work` | Open `work` in a native window. Closing the window detaches it. |
| `yinz watch work` | Follow a client's view without sending input. |

For [unattended jobs](automation.md), `yinz attach --create-background builds`
starts a session without opening a client. Address it by name with commands
like `yinz --session builds action list-tabs --json`.

## Switch sessions or find a pane

Click the host name in the tab bar to open **Switch session…** directly.
For more ways to find work, open the palette with `Ctrl+Alt+p`.

- **Switch session…** lists running and saved local sessions and live
  sessions on [remembered SSH hosts](remote.md#find-create-and-switch-sessions).
- **Find pane…** and **Find tab…** search running sessions on the current
  host by pane title or tab name.

### Bookmark a session in a native window

Press `Ctrl+Shift+B` to bookmark the current session or remove its bookmark.
Use `Ctrl+Shift+1` through `Ctrl+Shift+9` to jump to a running session.
To restore a saved session, use **Switch session…**.

Windows using the same data directory share bookmarks across restarts.
Use **Manage session bookmarks…** to assign, replace, renumber or clear them.

Once you visit a bookmark, the window stays connected when you switch
away. Only the visible session gets input. If it ends or disconnects,
the window switches to another connected bookmark if available. Closing
the window releases all its connections.
See [bookmark status and cleanup](../native-terminal.md#session-bookmarks-and-switching).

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

You can move panes and tabs between running sessions on the same host.
Terminal programs keep running. Plugins restart. **Moving the last pane
or tab can end the source session and remove its saved layout.**

- **From the destination**, choose **Warp pane…** or **Warp tab…** in
  the palette and select the source session.
- **From the source**, run one of these commands to move work to a
  session named `research`.

| What to move | Command |
| --- | --- |
| Focused pane and its hidden companions | `yinz action warp-pane --to-session research` |
| Entire focused tab | `yinz action warp-tab --to-session research` |

A pane normally lands in a new tab. Add `--focused-tab` or `--floating`
to `warp-pane` to use the destination's active tab. Moving one member of
a stack list moves the whole list. Look up the new IDs at the destination.

Compatible sessions preserve scrollback, the alternate screen, cursor,
links and input modes. Graphics, large snapshots or older versions can
trigger a text-only transfer. Yinz warns you when this happens.
See [transfer limits and exceptions](../CLI_CAPABILITIES.md#pane-and-tab-transfers).

## Know what survives

| What happened | What to do |
| --- | --- |
| You detached or closed a native window | Reattach to the live session. |
| You quit or the machine restarted | [Restore the saved layout](#restore-a-saved-layout) and restart commands. |
| The server crashed | [Check for surviving processes](#reclaim-a-surviving-process) before restarting anything. |

If your terminal closes unexpectedly, `on_force_close` defaults to `"detach"`.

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

Replace `ID` with the listed supervisor ID and `work` with a running
session. Adoption opens a new tab unless you request `--focused-tab` or
`--floating`. [Remote panes](remote.md#keep-working-through-an-outage)
use a token from the remote host.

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
