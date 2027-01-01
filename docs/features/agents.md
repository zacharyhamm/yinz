# Coding agents and projects

[All features](README.md) · [Sessions](sessions.md) · [Remote work](remote.md)

Use **Agents** to find conversations that need an answer,
**Archived agents…** to revisit past runs or
[the CLI](#coordinate-workers-from-a-shell) to coordinate workers.

## Start a conversation

Install your provider's CLI and sign in on the agent host. **New agent**
offers Codex, Claude Code, Pi, Cursor, Muse and Antigravity (`agy`).
[Manifest plugins](../AGENT_CLI.md#manifest-agent-plugins) can add providers.

### Set up activity reports

Hooks report activity, questions, tool use and turn outcomes. For Codex,
Muse or Antigravity, run these on the agent host with `codex`, `muse` or `agy`.

```sh
yinz hooks install --agent codex
yinz hooks status --agent codex
```

Yinz supplies hooks for managed Claude Code and an extension for local Pi.
See [provider setup](../AGENT_CLI.md#provider-setup) for other launches.

To teach agents to use Yinz, browse `yinz skills list` or install the
bundle for Codex with `yinz skills install --agent codex`. For a
[plugin agent](../AGENT_CLI.md#manifest-agent-plugins), pass the path to its
`plugin.kdl` or directory instead of a name.

### Launch an agent

1. Press `Ctrl+e`, then `n` for **New agent**. Use `Tab` to move and
   `Enter` to open a field.
2. Choose a provider and project or the current directory. Add an
   optional prompt. Leave model blank and keep **Agent default** for
   reasoning and approvals to use provider settings.
3. For a separate worktree, name the **Branch** and check that **Base**
   (initially `main`) exists. To edit the chosen folder directly, clear
   **Create and switch branch**. This also clears **Use worktree**.
4. Choose **Create agent**. Press `Ctrl+e`, then `a` to find it in **Agents**.

For the focused pane's directory and environment, including SSH, press
`Ctrl+Alt+p` and choose **Spawn … agent in current directory**. Search
for `codex new tab` or `codex new tab group` to choose a project and
worktree on the session host. Both focus the agent. The second needs
tab groups.

In Bubblewrap the same repository stays sandboxed. To leave the sandbox
for another project, verify the path before choosing **Launch on host**.

**Duplicate** (`Ctrl+e`, `d`) keeps the provider. **Fork** (`Ctrl+e`, `f`)
lets you choose one. Both start new conversations **in the same checkout**.
To continue an existing conversation, use [Resume](#return-to-past-work).

In **Configuration…**, set **Agent width (columns)** to 80 or more to
limit line length. **Double Escape** requires two presses within one
second to send Escape. **Agent colors** defaults to
[matching Claude and Codex to your theme](../agent-theme-mapping.md).

## Set up a project

A project names a folder across sessions. Yinz also discovers Git
projects as agents work. It matches checkouts by `origin` or, locally,
by shared Git directory when no origin exists.

In the palette, choose **Switch current project…**.

- **Create new project…** creates a folder under an existing parent and
  initializes Git on `main`. Commit before creating a worktree.
- **Adopt existing project…** remembers a folder with or without Git.

Use paths on the session host, even from SSH. Both choices offer to open
a terminal or agent. Press `Esc` after saving to defer. For
[SSH launches](remote.md#launch-a-remote-agent) choose an existing remote checkout.

### Manage projects from a shell

Register the repository from its root in a Yinz shell.

```sh
yinz action project-remember storefront --root "$PWD"
yinz action project-list
yinz action project-open storefront
```

`project-open` opens a tab. To label an existing tab by
[stable ID](automation.md#choose-the-session-and-target), use
`yinz action project-assign storefront --tab-id 2`. The label lasts
for the session and takes precedence in `yinz agent list --project storefront`.
Pane directories stay unchanged.

### Prepare a project environment on Linux

[Bubblewrap](../BUBBLEWRAP.md) gives a checkout and its worktrees a
private home. Review the declarations, run `yinz bubblewrap prepare`,
then add `--bubblewrap` to `yinz agent spawn`. Agents retain network
access and can control Yinz on the host.

## Find the agent that needs you

Press `Ctrl+e`, then `a` for **Agents** across sessions on this host.
Agents that **finished** while you were looking elsewhere come first,
followed by agents waiting for an answer to a question. Within each group,
including all remaining agents, the newest recorded prompt comes first.
Prompts from people and automation both count. Open Agent info or focus
the pane to clear **finished**. Reopen the list to refresh its order.

Other sessions save finish times in their checkpoints, so you can close
the palette while agents work. For older sessions that omit finish times,
the palette can mark a finish only if it saw the agent working first.

Search by project, branch, activity or reply. Try `provider:codex state:waiting`
or `project:storefront branch:review-cart`. **Agent filters…** lists fields.

| In Agents | Action |
| --- | --- |
| `Up` or `Down` | Visit matching agents. |
| `Tab` or `Shift+Tab` | Cycle through matches waiting for input. |
| `Ctrl+Enter` | Focus the pane, switching sessions if needed. |
| `Enter` | Read the conversation in **Agent info**. |

In **Agent info**, press `Tab` to move between fields or `?` outside
a text field for shortcuts.

- Use `[` and `]` to jump between prompts. Press `/` to search or
  `Enter` to open an event. Follow a live reply with `End` on the
  latest page, or choose **Latest / Refresh** from older results.
- Press `p` to compose. Paste several lines or use `Shift+Enter` where
  supported. `Enter` sends.
- Press `Ctrl+r` in the prompt field to search past prompts across
  sessions sharing the data directory. `Enter` replaces your draft
  with the selection. `Esc` keeps it.
- Press `d` for **Details**. An idle agent may have failed. Check its
  reply or prompt outcome.

**Tokens** shows the live conversation total. **In** and **Out** show
input and output tokens when reported. A cost includes its currency, and
`~` marks an estimate. Open **Details** for exact counts and the full
reported amount. These figures update as the agent reports them and
require no subscription login.

[Account quotas](#provider-quotas) show provider limits and reset times
separately. The status bar shows the weekly percentage **remaining**.

**Sending can replace a draft in the agent's terminal.** Check for human
input first. `Esc` stops waiting even if the prompt arrived. An unchanged
retry keeps the submission ID. The palette requires a conversation ID.
Send subagent follow-ups to the parent.

[Bind `agent_waiting`](plugins.md#respond-to-events) to receive notifications.
`Alt+a` activates the latest pending notification and `Alt+u` returns.
You can also [reply from a browser or phone](web.md).

### Session usage

The single-line adaptive status bar follows each client's focused agent.
For example, `◔ 72% 12.6k tok ~1.24 USD` means 72% of the weekly quota
remains, the current session has used about 12,600 tokens and its estimated
cost is 1.24 USD. The `~` marks a provider estimate. Costs round to two
decimal places. A positive cost that would round to zero shows as `<0.01`.

Session totals appear when the live agent reports them, including through
plugin providers without account quotas. Unknown costs are omitted. The bar
hides session usage when focus is unclear, you switch to a shell or the
session ends. On narrow bars, cost disappears first, then tokens.

### Provider quotas

Yinz uses the server's `CODEX_HOME` and `CLAUDE_CONFIG_DIR`, which can
differ from the pane's. Quotas require a Codex subscription login and
app-server support or Claude OAuth. SSH and Bubblewrap panes omit host quotas.

Yinz caches Claude usage for five minutes and Codex usage for one.
Temporary errors mark values stale. Expired authentication clears them.
Hiding the panel stops requests.

## Coordinate workers from a shell

Follow the [CLI walkthrough](../AGENT_CLI.md#launch-and-submit-work).
For the [project above](#manage-projects-from-a-shell), replace `--cwd .`
with `--project storefront`. Set `--base` to the branch under review.
Only committed changes go into the new worktree.

For multiple workers, [group them beside your pane](../AGENT_CLI.md#placement)
and [watch their progress](../AGENT_CLI.md#subscribe-to-agent-lifecycle-events).
Save each submission ID to [check its outcome](../AGENT_CLI.md#outcomes-and-deadlines)
after a timeout or disconnect.

## Return to past work

In the command palette, choose **Resume past agent…**. Type words from
a prompt, reply or recorded tool activity, or part of a title, summary,
directory, model, project, session or run ID. Press **Enter** on a result
to resume that conversation in a new focused pane.

- To narrow the search, try `worktree:checkout provider:codex rollback`
  or `worktree:"release notes" title:publish`. **Filters…** lists all fields.
  The worktree filter matches the starting directory, last recorded directory
  or Bubblewrap checkout.
- **Resume agent by worktree…** lets you pick the original directory first,
  then search within it. Yinz uses the recorded starting directory when
  available and falls back to the last recorded directory. The same path
  on an SSH host is a separate choice.

Choose **Archived agents…** to inspect a run before resuming or to read
runs that can no longer be launched here. The table shows the title,
provider, model and effort, session, outcome and age. Highlight a row
to see its worktree and preview below the table when they don't fit.
Press **Enter** to open the timeline or jump to a search hit. Use
**Workers** for child conversations.

Open **Sort and filter…** to change **Sort by** with **←** and **→**,
then choose **Apply**. You can also type `provider:codex sort:title rollback`.
Use `sort:newest` or `sort:oldest` for storage order, or sort alphabetically
by `title`, `provider`, `model`, `session`, `outcome` or `worktree`.
Blank values come last. Ties keep the newest stored run first.

The palette shows up to 50 results, newest stored first by default. Global search
uses indexed words from up to 4,000 matching entries. It also checks the
newest 4,000 entries for tool output missing from the index. **Archived
agents…** checks that same window for text fragments when the index
finds no matches. Picking a directory searches for text fragments and
retained tool output within up to 50 eligible runs there, even if
newer matches elsewhere filled the global search. Both searches check up
to 20,000 candidate run records. **Partial results** means a limit was
reached. Add filters or more specific words to narrow the search.

A run can stay out of the archive while a session or
[surviving pane](sessions.md#reclaim-a-surviving-process) could still be using it.

From a shell, [restart an exited agent](../AGENT_CLI.md#restart-an-exited-agent)
or [search and repair archived runs](../AGENT_CLI.md#durable-archives).

### What gets saved and shared

**Treat the archive as sensitive.** It can contain prompts, replies, tool
arguments, output and errors. [Tool redaction](../AGENT_CLI.md#durable-tool-history)
can miss secrets.

The `agent-service` plugin can summarize idle panes and finished runs.
With an API key (`OPENAI_API_KEY` by default), it can send conversation
excerpts or terminal text to the configured OpenAI-compatible endpoint.
Without a key, Yinz can derive a local summary from a reported message.
Turn off **Agent summaries** in **Configuration…** or add this alias to
`config.kdl` to disable both.

```kdl
plugins {
    agent-service location="yinz:agent-service" {
        shared true
        summaries "false"
    }
}
```

Your alias replaces the [default one](../../yinz-config/assets/config/default.kdl).
Keep `shared true` so the session runs one agent service instead of one per
client. Plugin completions use a separate `plugin_completions` setting.

### Close an exited agent

At the agent exit prompt, press `Enter` to restart or `Esc` to close the
pane. For an eligible linked worktree, `Delete` previews removal of the
worktree and branch. A second `Delete` confirms.

Yinz checks that the checkout is clean and merged into the base branch
locally or on a freshly fetched origin. **Cleanup also removes Git-ignored
files**, including local secrets and build products. Check the ignored
entries before confirming. A whole ignored folder counts as one entry.
Yinz can detect changes to the list but can miss changes inside that folder.
