# Yinz automation capabilities

Select a session with `yinz --session NAME`. The CLI and plugin SDK use the host
controller for live agent operations. Timeouts never trigger automatic retries.

| Topic | Canonical interface | Boundary |
|---|---|---|
| Live agents | `agent list/status/spawn/prompt/wait/read/recover/send-keys` | Readiness, conversation guards, acknowledgement, and turn outcomes. Use `--json`. `wait --submission ID` resumes a particular prompt; `ready` allows text submission, including busy Claude steering; `wait --until idle` awaits all tracked activity. Project filtering is available on list. |
| Agent records | `agent register/runs/run/history-search/predecessors` | Registration uses `agent-service`. Archive queries use `project-store` and retain pagination and ownership filters. |
| Sessions and panes | [`attach --remote HOST SESSION`](REMOTE_SESSIONS.md), `list-sessions`, `action list-panes/list-tabs/new-pane/new-tab/dump-screen/pane-wait`, pane and tab actions, `pty-host`, `action open-sessions` | General programs, remote placement, output, exit, and closure waits. `open-sessions` only opens the session list for the last active client. Use `list-sessions` to read sessions. |
| Projects | Named project commands under `action` | Preserve domain rules and guarded configuration writes. |
| Plugin data | `data catalog/fetch/count/apply` | Advanced fallback for records without domain commands. |
| Agent archive index | [`data index-archive`](AGENT_CLI.md) | Only for an archive too large for sessions to index. Works on local files without a session, and blocks shared writes of all sessions while it runs. |
| Plugins | `plugins start/reload/stop`, `list --running`, `call`, `keys`, authoring and validation | Direct session lifecycle. Use native file tools to inspect source. |
| Coding-agent skills | `skills list/show/install` | Four separate topics. Installation is explicit and does not replace customized skills without `--force`. |

The Agents panel’s summaries and inferred attention indicators are UI observations.
They do not establish readiness.
Use spawn, wait, then prompt. Automation spawn inputs reject `prompt` and `reuse_prompt`.
UI and SDK launch prompts remain supported. Guarded prompts support Claude Code, Codex, Muse,
Pi, and Antigravity (agy), subject to their reporting and completion prerequisites.
Retain prompt `submission_id` values to retrieve exact turn outcomes after dialogs or timeouts.
Submission records are bounded and kept in memory; they are not durable idempotency keys.
Use general pane commands for arbitrary programs, deliberate raw input, close, or restart.

Basic live operations do not require `agent-service` or `project-store`. Registration and archive access do.
`action agent-report` remains hook ingestion. The former `action agent-*` control commands,
`hocus skills install`, and `workflow show --json` are removed without aliases.

Native file, Git, web, and external-service tools remain appropriate for work outside
these Yinz interfaces.

## Clipboard history

Yinz appends clipboard submissions to the `clipboard_history` entity in
`shared:yinz`, stored in the data directory's `plugin-data.db`. Selection copies,
explicit copy actions, plugin copies, and terminal OSC 52 writes are included.
Repeated and empty values are retained without automatic pruning.

Records contain `copied_at_ms`, `host_id`, `yinz_session_name`, `destination`
(`system`, `primary`, or `command`), and `content` as a blob of UTF-8 bytes,
including embedded NULs. The existing `data catalog/fetch/count` commands can
inspect the records; no clipboard browser is provided.

Command copies are recorded after their stdin transfer completes, allowing
clipboard owners such as xclip to remain alive. Known spawn and transfer failures
are omitted. OSC 52 copies are recorded after output submission; terminals do not
acknowledge delivery. Persistence errors are logged without failing the copy.

## Missing tabs and panes

An action that names a tab or pane that does not exist prints an error and exits
with a non-zero status. `go-to-tab-name NAME --create` creates the tab instead and
prints its ID. With no client attached, it creates the tab without focusing it.

## Slow and blocking actions

If the session does not confirm an action in time, the command prints `Action … was
not confirmed in time; it may still take effect` and exits with status 2. Look at the
state of the session before you repeat such an action, for example with
`list-panes` or `list-tabs`.

`dump-layout`, `list-clients`, `new-tab`, `notify`, `override-layout`,
`start-or-reload-plugin` and `go-to-tab-name NAME --create` have 30 seconds, because
they can wait for programs, plugins or a notification policy. Most other actions have
one second. Launching a plugin pane and waiting for a command have no limit.

`write`, `write-chars`, `send-keys` and `paste` are confirmed when the program's
terminal has taken the input. If the program does not read, they exit with status
2, and the input stays queued for it. Do not repeat the command then, or the program
gets the input twice.

`send-keys` sends its keys one after another and waits up to a second for each. An
unconfirmed key does not stop it: it sends the remaining keys, prints the message
once and exits with status 2 at the end. A key that fails, for example because its
pane is gone, ends the command, and the keys after it are not sent. In the same way,
`rename-tab` without `--tab-id` still sets the new name if clearing the old one was
not confirmed.

An action sent while a session starts waits up to ten seconds for the first tabs.
If the session does not start in that time, or is ending, the action is not run,
and the command says so and exits with status 2.

`new-tab` prints the ID of the tab. For a layout with several tabs it prints one ID
per line.

With `--block-until-exit`, `--block-until-exit-success` or
`--block-until-exit-failure`, `new-tab` waits for the command it was given:

- It prints the ID of the command's pane, such as `terminal_7`, instead of the tab's.
- It exits with the command's status, or with 2 if there is none, because a signal
  ended the command or its pane was closed.
- The command runs in the first empty pane of the layout. `new-tab` waits for that
  pane only. A tab without an empty pane is refused and does not open.
- A layout with several tabs runs the command in each. The next tab opens when the
  command has succeeded in the one before. Any other status ends `new-tab`, which
  exits with it.

## Where a new tiled pane opens

Without a direction, `action new-pane` divides an existing pane across its longer
side. Yinz never divides a dimension with a fixed size, such as `size=20` in a
layout, so a pane with fixed rows is divided into columns and a pane with fixed
columns into rows.

- With `stacked_resize` on, a pane that a client opens starts from that client's
  active pane. If that pane is in a stack with room, the new pane joins it. If the
  pane cannot be divided, the new pane forms a stack with it. A pane that is fixed
  in both dimensions is stacked only if no other pane can be divided.
- Otherwise the largest pane that can be divided is. If there is none, the new
  pane joins a stack that has room.

A pane that joins the stack you are working in opens there, and the focus goes to
it. This also holds with `--tab-id` and `--near-current-pane`, which otherwise leave
the focus on your pane, and for a pane that is embedded by its ID or moved to the tab
with `action pane-move-to-tab`.

With `--no-focus`, a new pane that joins the stack you are working in does not open
it. Your pane stays open and keeps the focus, and the new one is a closed member of
the stack.

A new pane is hidden only if none of this is possible. It keeps running, and can be
shown by its ID.

## Closed panes

A subscriber to a pane's output receives one pane-closed message when the pane
closes. This includes a pane that another pane replaces in place and closes, and a
pane that a layout override leaves out. A pane that is only hidden, or that the
override retains, stays subscribed.

## Tab groups

Create a group with a fresh tab and capture its stable ID:

```sh
group_id=$(yinz action new-tab-group --name work)
yinz action list-tab-groups --json
yinz action go-to-tab-group-by-id "$group_id"
yinz action rename-tab-group review --group-id "$group_id"
yinz action close-tab-group-by-id "$group_id"
```

Creation focuses the new group and prints only its group ID.
IDs are unsigned 32-bit numbers, including zero.
Closing a group closes all its tabs and uses the existing session quit guard.
If a plugin guards a pane in any of its tabs, the close fails and the group keeps every tab.
This check comes before the session quit guard.

Use `go-to-tab-group-name NAME --create` to select a group or create it when missing.
Name lookup matches the displayed name exactly.
When multiple groups have the same displayed name, lookup selects the lowest ID.
This command prints an ID only when it creates a group.
Project-derived names can override stored names in the display and in name lookup.

`list-tab-groups` prints a table.
With `--json`, it prints an array with `id`, `name`, `active`, and `tab_ids` for each group.
Groups are ordered by ID. Tab IDs follow the group's tab order.
`current-tab-group-info` prints the current group's name and ID.
With `--json`, it prints one record with the same fields.

`rename-tab-group NAME` and `close-tab-group` act on the current group.
Both accept `--group-id ID`.
The explicit forms are `rename-tab-group-by-id ID NAME` and `close-tab-group-by-id ID`.

Use `go-to-next-tab-group` and `go-to-previous-tab-group` to cycle through groups.
Each group remembers its focused tab.
Use `go-to-tab-in-group INDEX` to select a tab by its one-based position in the current group.
Use `move-pane-to-next-tab-group` or `move-pane-to-previous-tab-group` to move the focused pane and follow it.

## Pane and tab transfers

`action warp-pane` and `action warp-tab` negotiate semantic terminal state with
the destination. Supporting sessions preserve both screen buffers, normal-screen
history, cursors, scroll margins, input modes, hyperlinks, and palette associations.
Hidden companion panes use the same transfer. The terminal is restored at its
source dimensions and then resized to its destination content area before buffered
output and live reads resume. Destination pane IDs and placement remain local.

If the destination lacks support, the terminal has graphics or incomplete state,
or a snapshot exceeds the transfer budget (4 MiB per pane, shared across a tab's
32 MiB allowance), Yinz uses its bounded ANSI text transfer. The command/plugin
result and server log warn which pane was affected and why. This fallback loses
terminal modes and alternate-screen semantics; semantic snapshots are never
truncated. No additional confirmation is required. An invalid incoming semantic
snapshot rejects adoption and invokes source recovery. Failed adoption returns
consumed local buffered output for replay after the source snapshot, while remote
brokers replay from the original transfer offset.

This preserves future transfers. It cannot recover rows already lost from a
damaged pane, and fullscreen application transcripts remain application-owned.

A session stays open while its last tab or pane moves, so a failed transfer returns
to it. Once the destination has everything, the source session ends and leaves no
saved session to restore: its programs now run in the destination. An existing save
stays if a hidden terminal ends with the source session, or if
`session_serialization` is off there. If a plugin guards the source session against
quitting, it does not end. It opens a new tab and asks for confirmation instead.
