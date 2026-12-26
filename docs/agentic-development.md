# Developing with coding agents

This fork already covers most of an agent's development cycle. The main gaps were between existing features:
finding an agent that needs input, moving a planned task into a working session, and choosing launch settings.
This change connects those steps through the existing launcher and agent panel.

The implementation has four main parts:

| Part | Role | Source |
| --- | --- | --- |
| Agent launcher | Select an agent, project, branch, worktree, and execution environment | `yinz-builtins/src/new_agent.rs`, `yinz-agent-runtime/src/launch.rs` |
| State and history | Receive agent hooks, track panes, record runs, and produce summaries | `default-plugins/agent-service/src/plugin.rs`, `default-plugins/agent-proto/src/agents.rs` |
| Agent panel | Browse live agents and archived runs, read transcripts, and resume conversations | `yinz-command-palette/src/command_palette_agent.rs` |
| Projects | Remember projects and manage their configuration through the CLI | `default-plugins/project-store/src/plugin.rs`, `default-plugins/project-data/src/projects.rs`, `yinz-cli/src/projects.rs` |

Use the shipped keybindings to open **New agent** with `Ctrl e`, then `n`.
Open the agent panel with `Ctrl e`, then `a`.
Custom configurations can bind the `new-agent` and `agents` aliases to other keys.

To give an agent its own tab, open the command palette with `Ctrl Alt p` and
search for the provider and destination. For example, `codex new tab` launches
Codex in a new tab in the current group. `codex new tab group` starts it in
the first tab of a new group when tab groups are enabled. Both actions use
the focused pane's working directory and execution environment and move
keyboard focus to the new agent.

The panel is the agent list on the left and the agent conversation on the right.
The panel contains the **Agents** list.
Its own tab bar is the keyboard route between them: `Shift+Tab` from a tab's list reaches the bar, `←` and `→` switch tabs, and `Enter`, `↓`, `Tab`, or `Esc` return to the tab's list.
`Tab` and `Shift+Tab` move focus between the panel tab bar and the active view.
Press `?` in the list for a key sheet of every key the current tab answers.
A hint line too narrow for all of its keys drops whole keys from its end.
The Agents footer ends with `? keys` when there is room.
Type `/keys` in the conversation for every key in the panel.

`Esc` steps back before it hides the panel: it leaves an event being read, a question, a search or filtered view, the tab bar, or the key sheet first.
Clicking a pane under the panel, or moving the keyboard to one, also puts the panel away.
The panel follows you to another tab without the keyboard.
Moving the keyboard to another pane there puts it away, but clicking the pane that already has the keyboard changes nothing: click the panel or press `Ctrl e a` first, then `Esc`.
`Ctrl e a` brings it back on the same tab, with the keyboard in that tab's list. `Ctrl e o` moves it one corner clockwise.
Drag the divider, or type `/split 40` or `/split 35%` in the conversation, to change how the width is shared.
The `width`, `height`, `split`, and `pad` keys in the `agent` block of `config.kdl` set the starting size (60%, 66%, 50%, and 3 by default).
agent reports a value it cannot read in the conversation and uses the default instead.

The **Agents** list shows live counts of agents by state: needing input, working, idle, held, exited, and unknown.
Each live agent has a name and state line, followed by its current tool, question, or task title.
The panel uses these two-line rows when the panel is at least eight rows tall and the list is at least 24 columns wide.
Smaller lists use compact rows.
The selected agent's details identify the tracking source, so observed activity is distinguishable from an explicit hook report.

Press `n` to select the next live agent that needs input.
This clears search, previous-runs, and waiting filters and keeps the full list visible.
Press `Enter` to focus that agent.
Press `w` to show only the agents waiting for input.
While an agent is waiting, the list and history footers start with `w waiting (N)`; a search or previous-runs view shows it right after `Esc/c clear`, and the waiting view reads `Esc/w all · N waiting`.
With nobody waiting, `w waiting (0)` follows the selection's own keys. A narrow pane can cut the count, like any other key.
The waiting view keeps project and branch labels and updates when agent state changes.
An agent stays in the view after it is answered, marked `no longer waiting`, until you move the selection off it.
The view stays on after `Enter` and after the panel is hidden. `w`, `c`, or `Esc` returns to the full list, and `/` or `p` leaves it for a search or the agent's previous runs.
Press `Enter` to focus the selected live agent, which also puts the panel away.
On an archived run, `Enter` moves into the run's history, and a second `Enter` reads the event.
Use `/` to search history and `r` to resume a selected archived run. A resume that starts puts the panel away.
The agent resumes in the folder where its conversation started, even if it moved to another one later. Runs recorded before Yinz kept that folder resume in their last one.
A run that was active when its session on this host was killed is listed as `Session stopped` and can be resumed too.
Such a run stays out of the archive while an agent can still be on it: while any session on this host has the conversation open, or a running session does not say which agents it has.
A server that crashes leaves its panes running. Find them with `yinz pty-host list`. Take one over with `yinz pty-host adopt <id>`, or end them all with `yinz kill-session <name>`, if they are still orphaned.
An adopted pane keeps active runs from its former session out of the archive until its command ends, even before the agent reports again. Until Yinz knows which conversation the adopted pane is on or its command ends, it also hides active runs from other stopped sessions. Older supervisors cannot report former sessions, so their running panes can also hide stopped sessions’ runs.
A run on a remote machine is not listed, because that machine keeps its panes for a while after the session is gone.
`D` and `F` open **New agent** to duplicate or fork the selected agent.
The panel stays up under the launcher, so `Esc` in the launcher returns the keyboard to the Agents list; an agent it starts is focused, which puts the panel away.
The footer changes with the current selection to expose these actions.

Waiting means the same thing as the existing `!` marker and the `agent_list` tool's `awaiting_confirmation` field.
An agent hook takes precedence. Without hooks, the existing fallback requires an idle pane and a summary matching its current screen.
An exited agent or a stale summary does not count as waiting. The `◆` marker identifies agents with a hook feed.

## Agent awareness and Corgi

Corgi separates an agent's execution state from its need for attention.
Its sidebar combines status counts, two-line agent rows, current activity, and navigation to agents that need input.
Its detail cards add recent work phases, child agents, context occupancy, and observed token usage.
Here, awareness means helping the user understand concurrent work. It does not mean agents automatically know what other agents are doing.

Yinz adopts the live overview, activity rows, tracking-source details, and next-waiting navigation through its existing agent service.
Hook reports take precedence over inferred activity. Terminal activity and summaries can describe work, but neither proves that a turn completed successfully.

Corgi also retains unread completion receipts and can generate activity phases with a separate model.
Yinz does not add those features in this change.
Unread receipts need reliable completion events and acknowledgements tied to the displayed conversation.
Context meters and child-agent graphs need provider data that Yinz does not yet collect consistently.
Model-generated activity phases would also require inference settings and explicit handling of model usage.

## Closing an exited agent

When an agent exits, a prompt over its pane can restart it with `Enter` or close the pane with `Esc`.
If the agent's folder is gone, a restart fails. The pane says which folder is missing and can be restarted once the folder is back.
In a linked worktree that is not on the base branch, `Delete` offers to remove the worktree and its branch and close the pane. A second `Delete` confirms.
The worktree must be clean, and its commits must be merged into the local base branch or its freshly fetched origin branch.

Files that Git ignores do not make a worktree unclean, but they are deleted with it.
The confirmation counts them and names up to three of the first ones, for example `Also deletes 2 ignored entries: .env, target/`. Long names are shortened, and names for which a small pane has no room are left out. A folder that is ignored as a whole counts as one entry.
If Git cannot list them, the confirmation says so.
If the entries change after the confirmation, or can no longer be checked, Yinz keeps the worktree and branch. Press `Delete` again to review the current entries. Changes inside a folder that counts as one entry are not noticed.

## Projects in the command palette

Open the palette with `Ctrl Alt p`. You can also find both actions under
**Switch current project…**.

- **Create new project…** takes a path for a new folder under an existing
  parent. Yinz initializes a Git repository on `main` and registers it.
- **Adopt existing project…** registers an existing folder, including a
  folder without Git. It leaves files, branches and Git settings alone.
  Leave the path blank to use the focused pane's directory when the form
  offers that option.

Paths are absolute on the machine running the session. You can use `~` for
your home directory. For an SSH pane, enter a path on the session host.
Leave the project name blank to keep the registered name. If the folder
is unregistered, Yinz uses the folder name.
You can give a discovered project a permanent name and keep its worktree
settings and history. A name already used for another folder is rejected.

Yinz selects the saved project. Choose **Open terminal** or launch an agent
in the project folder, a new tab, or a new tab group. Press Esc to keep the
project without opening anything. From **Spawn … agent in project…**, you
can also create and launch in one step or adopt a folder and choose where
to open the selected provider.

## Launching agents

The launcher now offers **Reasoning effort** and **Approval mode** alongside **Model**.
The choices come from the existing launch planner and change with the selected agent.
The default choice preserves the agent's own configuration. Selecting an agent does not carry another agent's permission override forward.
Cursor requires an explicit model when an effort is selected. Unsupported combinations produce a launch error.

Duplicate and fork still start fresh conversations in the source pane's location.
They now use the shared launch planner, which supplies Claude's state hooks on local and SSH launches.

`yinz agent spawn` preserves the attached client's active pane and tab.
Workers use tiled placement. When space is insufficient, the worker uses another tab or creates a tab in the background.

For managed Codex launches, do not combine `--resume ID` or `--resume last` with `--permission-mode`.
Omit `--permission-mode` to resume through Yinz's bridge, or start a new conversation with the requested mode.
Yinz rejects this combination before it creates a pane, branch, or worktree.
JSON launches with `hooks:false` bypass the bridge and retain native Codex argument handling.

On each host with installed Claude hooks, rerun `yinz hooks install --agent claude` after this update.
Refresh project installations with `--project` or `--project-dir PATH` too.
Version 10 scripts skip reporting when a structured launch supplies inline hooks.
Older scripts still produce duplicate reports until refreshed. Third-party hooks remain unchanged.
Inline hooks report through the broker on SSH panes and through the local session on local panes.
Ordinary shell launches continue to use installed hooks.

Pane replacement now replays terminal output that arrives before the replacement is placed.
Buffered output is applied before newer output, so a fast startup cannot leave a blank replacement or reverse its first output chunks.

The next useful improvements need more than a shortcut:

- **Persistent task ownership:** associate a todo with a run, then show its outcome and prevent accidental duplicate dispatch.
  This needs rules for resumed runs, several agents on one task, and shared database ownership.
- **Build coordination:** show which runs are testing the same checkout or using the same build directory.
  A useful implementation needs actual process and artifact ownership, including project-specific build commands.
- **Hook diagnostics:** distinguish missing hooks, missing transcript access, and an agent that has not reported yet.
  Existing hook status commands and the `◆` marker provide pieces of this, but the panel lacks a guided recovery action.
- **Summary request results:** report a rejected or failed summary request directly in the panel.
  The current request relies on later run updates. After about 70 seconds without a new summary, the panel says `no new summary · s to try again`, but it cannot tell a rejected request from a slow one.

These follow-ups should extend the existing run and store ownership mechanisms.
The first iteration adds no task scheduler, new database schema, or separate build runner.

Tool history includes `tool_call` and `tool_result` entries, with worker attribution and bounded,
redacted arguments, output, and errors. Search retained names or payload text with
`yinz agent history-search 'exec_command'`. Read the complete retained payload with
`yinz agent run RUN_ID --from-revision REVISION --limit 1`. Normal pages set
`tool.payload_omitted`, which differs from capture truncation. Upgrade all database-sharing
Agent plugins and servers together for schema v4. Refresh Pi hooks on remote hosts too.
See [the agent CLI guide](AGENT_CLI.md#durable-tool-history) for payload fields, limits, redaction caveats, provider gaps,
and adapter refresh commands. No historical import is performed.
