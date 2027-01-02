# Pane and tab command reference

See [shell automation](features/automation.md) for targeting and examples.
The actions below follow `yinz action`. Use `yinz action COMMAND --help`
for flags. [Agent prompts](AGENT_CLI.md) have separate deadlines and results.

## Missing tabs and panes

Missing targets normally produce an error and a nonzero exit status.
`go-to-tab-name NAME --create` creates a missing tab and prints its ID.
With no attached client, it leaves the tab unfocused.

## Slow and blocking actions

**An unconfirmed action exits with status 2 and can still take effect.**
Inspect `list-panes` or `list-tabs` before retrying. A startup timeout
(10 seconds waiting for the first tabs) or shutdown refusal also returns
2, but the action never runs in those cases.

| Confirmation window | Actions |
| --- | --- |
| 1 second | Most actions, including each key in `send-keys` |
| 30 seconds | `dump-layout`, `list-clients`, nonblocking `new-tab`, `notify`, `override-layout`, `save-session`, `start-or-reload-plugin`, `go-to-tab-name NAME --create` |
| No general deadline | Pane and tab group creation, plugin launches, `reconfigure`, `rename-session`, `run-macro` and command waits |

Input confirmation means the terminal accepted the input. It can stay
queued after a timeout. `send-keys` continues after an unconfirmed key
but stops on failure. Without `--tab-id`, `rename-tab` tries to set the
new name even if clearing the old name timed out.

### Command exit status

Use one wait option with `yinz run`, `action new-pane` or, where supported,
`action new-tab`. Closing the pane ends any wait.

| Option | Return when |
| --- | --- |
| `--block-until-exit` | The command exits. |
| `--block-until-exit-success` | It exits with status 0. |
| `--block-until-exit-failure` | It exits with nonzero status or a signal. |
| `--blocking` (panes only) | The command finishes and its pane closes. |

A blocking command returns the program's exit status, or 2 if unavailable
(e.g. a signal, early closure or transfer to another session).

`new-tab` normally prints tab IDs, one per line. With an exit wait, it
prints the command's pane ID and waits only for that pane. Each tab needs
an empty pane for the command. Yinz uses the first one and opens the next
tab of a multi-tab layout only after success.

## Where a new tiled pane opens

With no direction, `new-pane` splits along the longer dimension and
respects fixed sizes.

- With `stacked_resize`, try the active pane. Join its stack if possible,
  or start a stack if it cannot split. A pane fixed in both dimensions
  stacks only when no other pane can split.
- Otherwise split the largest eligible pane, then try a stack with room.
- If neither works, the pane runs hidden. Show it by ID.

Joining the active stack normally focuses the new member. `--no-focus`
leaves the old pane active and the new member collapsed.

## Closed panes

In `yinz subscribe --format json`, a closed pane emits one `pane_closed`
record, including when an in-place replacement closes it or a layout
override omits it. Hidden or retained panes stay subscribed. Raw mode
emits no closure record.

## Tab groups

```sh
group_id=$(yinz action new-tab-group --name work)
yinz action list-tab-groups --json
yinz action rename-tab-group review --group-id "$group_id"
yinz action go-to-tab-group-by-id "$group_id"
```

- Creation focuses a fresh tab and prints only the group ID (zero is valid).
  `go-to-tab-group-name NAME --create` prints an ID only on creation.
  Exact displayed names count, including project overrides. Ties select
  the lowest ID.
- `list-tab-groups --json` returns groups by ID with `id`, `name`, `active`
  and `tab_ids` in tab order. `current-tab-group-info --json` returns one.
  Groups remember their focused tab. `go-to-tab-in-group INDEX` is one-based.
- `rename-tab-group` and `close-tab-group` default to the current group.
  Both accept `--group-id ID`. Closing affects **all tabs**. A guarded
  pane blocks the entire close before Yinz checks the session quit guard.

## Pane and tab transfers

[Warp](features/sessions.md#move-running-work) preserves both screen buffers,
scrollback, cursors, scroll margins, input modes, links and palette associations
when both sessions support it. The destination resizes restored terminals
before replaying buffered output and assigns its own IDs.

Graphics, incomplete state, incompatible destinations or oversized snapshots
trigger a warning and a bounded ANSI text transfer. This loses terminal modes
and alternate-screen behavior. The limit is 4 MiB per pane and 32 MiB per tab,
divided among its panes. An invalid snapshot triggers source recovery.

The source stays open until the transfer succeeds. Moving its last pane
or tab normally ends the source session and removes its saved layout.
An existing save survives if a hidden terminal ends with the source or
`session_serialization` is off. A quit guard opens a new tab and asks for
confirmation instead.

## Clipboard history

Yinz stores copies in `shared:yinz`'s `clipboard_history` entity in
`plugin-data.db`. Selection, explicit, plugin and OSC 52 copies count,
including repeats and empty values. There is no automatic pruning.

Inspect records with `yinz data catalog`, `fetch` or `count`. Fields are
`copied_at_ms`, `host_id`, `yinz_session_name`, `destination` (`system`,
`primary` or `command`) and `content` (UTF-8 bytes, including embedded NULs).

Command copies are recorded after successful stdin transfer. OSC 52 records
submission only because terminals do not acknowledge delivery. Storage
errors are logged without failing the copy.
