# Developing with coding agents

The implementation has four main parts:

| Part | Role | Source |
| --- | --- | --- |
| Agent launcher | Select an agent, project, branch, worktree, and execution environment | `yinz-builtins/src/new_agent.rs`, `yinz-agent-runtime/src/launch.rs` |
| State and history | Receive agent hooks, track panes, record runs, and produce summaries | `default-plugins/agent-service/src/plugin.rs`, `default-plugins/agent-proto/src/agents.rs` |
| Command palette | Browse live agents and archived runs, read transcripts, and resume conversations | `yinz-command-palette/src/command_palette_agent.rs` |
| Projects | Remember projects and manage their configuration through the CLI | `default-plugins/project-store/src/plugin.rs`, `default-plugins/project-data/src/projects.rs`, `yinz-cli/src/projects.rs` |

## Agents in the command palette

With the default bindings, press `Ctrl+e`, then `a` for **Agents**. Use
`Ctrl+e`, then `n` for **New agent**. You can also open the palette with
`Ctrl+Alt+p` and search for **Agents…**, **Archived agents…** or **Spawn**.

In the command palette, **Agents** opens with the most recent replies first.
Replies and status changes update rows in place. Reopen **Agents** to refresh the order.

Search for `codex new tab` to give Codex a tab in the current group, or
`codex new tab group` to start it in the first tab of a new group when groups
are enabled. Both commands let you [choose a project](#projects-in-the-command-palette)
and a worktree or project folder. Even from an SSH pane, you browse projects
on the session host. A Bubblewrap pane keeps its sandbox for the same
repository and asks before launching on the host outside it. Keyboard focus
moves to the new agent when it starts.

Use **Spawn … agent in current directory** to keep the focused pane's
working directory and execution environment, including SSH.

### Find a live pane

The heading counts agents matching your query. The symbols match the cards
below it. `!` means waiting for input, `●` working and `○` idle. `⌖` marks
your focused pane. A peer session name beside the pane number distinguishes
panes with the same number. An SSH host is shown separately with `@`.
A line starting with `↳` previews the last retained reply, which can predate
the current question. On short cards the question takes priority.

- Type to search titles, current activity, project and branch labels, or
  reply previews. For example, try `provider:codex state:waiting` or
  `project:frontend branch:release`. Quote values with spaces, as in
  `directory:"my project"`. **Agent filters…** lists the available fields.
- `Tab` and `Shift+Tab` cycle through waiting agents in the filtered list.
  `↑` and `↓` visit all matches. With a query, the best matching agent is
  selected automatically. Press `↑` from the first match for the filters.
- `Enter` opens **Agent info**. `Ctrl+Enter` focuses a live pane directly,
  switching sessions if needed.

### Read and control a conversation

`Tab` and `Shift+Tab` move between Search, messages, the prompt field when
available, and action buttons. Outside the text fields, press `?` for keys,
`d` for Details, `p` to compose, or `Ctrl+Enter` to focus a live pane.
Details includes the tracking source. Idle alone does not prove success.
Worker conversations and their tool views are read-only. Return to the parent
agent to send a prompt or resume an archived run. On an action button,
arrows move between actions and `Enter` or `Space` runs the selected action,
including **Resume**.

| Goal | Keys |
| --- | --- |
| Select an event | `↑` / `↓` or `k` / `j` from the collapsed search or messages |
| Move between loaded prompts | `[` for previous, `]` for next |
| Review earlier work | `PgUp` / `PgDn` scroll. `Home` selects the first loaded event. Use **Load earlier messages** for more. |
| Catch up | In Messages, `End` selects the last loaded event and follows on the latest live page. From an older search hit, choose **Latest / Refresh** to leave the pinned context. A failed live read retries automatically. **Offline · Retrying** means updates have stopped until the same agent returns. |
| Search this run | `/`, type the query, then `Enter` to move to results. Wait for **Searching history…** to finish. `Enter` on a hit opens its context. `Esc` clears search in the parent view. |
| Read a message or inspect a tool group | `Enter` on the event. In a folded prompt, `j` / `k` move between sections, `Enter` toggles a fold and `v` switches to raw text. |
| Find inside an open reader | `/` searches the retained source, including folded sections and tool output. Matching is literal and case insensitive. `Enter` or `↓` advances, `↑` goes back. `Esc` restores the prior view and another `Esc` closes the reader. |

Paste a multiline prompt or use `Shift+Enter` or `Alt+Enter` for a new line
if your terminal sends those modifiers. `↵` marks a hard break. `↑` and `↓`
move within the wrapped draft. `Ctrl+r` recalls a past prompt for editing.
**Plain Enter sends the prompt and can replace a draft in the agent’s own
composer.** The palette checks the conversation ID before sending. When
there is no ID, you can draft but cannot send. A failed submission leaves
the draft in the open palette. **Focus** and **Resume** warn before
discarding drafts, including drafts in a parent view. Even if the pane
changes, choose **Focus**, then **Copy draft and stay** to copy the full
most recent draft. Check your clipboard before discarding any drafts.

During a send, `Esc` stops waiting. The prompt may already have arrived.
Check the pane before retrying. An unchanged retry uses the same submission
ID. Editing the text starts a new submission. If queued input exceeds the
limit, the palette discards that follow-up and warns you to re-enter it.

### Archived agents

Search **Archived agents…** from the main palette. Open a run to read its
history and use its **Resume** button when offered.
The agent resumes in the folder where its conversation started, even if it moved to another one later. Runs recorded before Yinz kept that folder resume in their last one.
A run that was active when its session on this host was killed is listed as `Session stopped` and can be resumed too.
Such a run stays out of the archive while an agent can still be on it: while any session on this host has the conversation open, or a running session does not say which agents it has.
A server that crashes leaves its panes running. Find them with `yinz pty-host list`. Take one over with `yinz pty-host adopt <id>`, or end them all with `yinz kill-session <name>`, if they are still orphaned.
An adopted pane keeps active runs from its former session out of the archive until its command ends, even before the agent reports again. Until Yinz knows which conversation the adopted pane is on or its command ends, it also hides active runs from other stopped sessions. Older supervisors cannot report former sessions, so their running panes can also hide stopped sessions’ runs.
A run on a remote machine is not listed, because that machine keeps its panes for a while after the session is gone.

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

**Spawn … agent in new tab…** and **Spawn … agent in new tab group…** open
the project picker on the session host, even if the focused pane uses SSH.
Select or adopt a project, then choose a worktree or type a branch name and
choose **Create worktree**. For a project without Git, choose **Spawn … agent**
in the project folder. **Change project…** keeps your provider and tab
destination. You can also choose **Create new project…** to launch in a new
repository.

From a Bubblewrap pane, the primary checkout and worktrees inside it use the
same sandbox. Yinz rejects an external worktree of that repository or an
unavailable sandbox. For a different repository, a folder without Git or a
new project, review the destination and choose **Launch on host** to run
outside Bubblewrap. **Cancel** is selected by default. Yinz opens the tab
only when you launch and moves keyboard focus to the new agent.

## Launching agents

The launcher now offers **Reasoning effort** and **Approval mode** alongside **Model**.
The choices come from the existing launch planner and change with the selected agent.
The default choice preserves the agent's own configuration. Selecting an agent does not carry another agent's permission override forward.
Cursor requires an explicit model when an effort is selected. Unsupported combinations produce a launch error.

The web app and the Agents command palette show the model and reasoning effort
in the agent list and details. Yinz starts with your launch choices and updates
each value when the main agent reports it. Moving a running pane or tab to another
session keeps the current values. Managed restarts and session resurrection start
with the original launch choices. Recorded runs keep the last known values,
including changes reported at shutdown. Unknown settings are omitted.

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
  Existing hook status commands provide pieces of this, but the palette lacks a guided recovery action.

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
