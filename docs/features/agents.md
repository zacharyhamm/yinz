# Coding agents and projects

[All features](README.md) · [Sessions](sessions.md) · [Remote work](remote.md)

Each agent runs in a pane. Use **Agents** to see who needs an answer and
**Archived agents…** to revisit conversations after their panes close.
To automate a task, [launch a worker from a shell](#coordinate-workers-from-a-shell).

## Start a conversation

Install your provider's CLI and sign in on the machine where the agent
will run. **New agent** offers Codex, Claude Code, Pi, Cursor, Muse and
Antigravity (`agy`). [Manifest plugins](../AGENT_CLI.md#manifest-agent-plugins)
can add providers. Support for prompts, hooks and resume varies.

### Set up activity reports

For Codex, Muse and Antigravity, install hooks before the first launch.
For Muse or Antigravity, replace `codex` with `muse` or `agy`.

```sh
yinz hooks install --agent codex
yinz hooks status --agent codex
```

Hooks report activity, questions, tool use and turn outcomes. Yinz
supplies hooks when it launches Claude Code and loads a reporting extension
when it launches Pi locally. If you also start agents directly from a
shell, see [hook installation](../AGENT_CLI.md#launch-and-submit-work).

Optional skills teach agents how to use Yinz. Run `yinz skills list` to
browse them or `yinz skills install --agent codex` to install them for Codex.

### Launch an agent

1. Press `Ctrl+e`, then `n` to open **New agent**. Use `Tab` to move
   between fields and `Enter` to open one.
2. Choose a provider and either a project or the current directory. You can
   add an opening prompt. Leave the model blank and keep **Agent default**
   for reasoning effort and approval mode to use the provider's settings.
3. By default, Yinz creates a branch in a separate Git worktree so your
   edits stay independent. Enter a **Branch** name and check that **Base**
   (initially `main`) exists. To work directly in the chosen folder, clear
   **Create and switch branch**. This also clears **Use worktree**.
4. Choose **Create agent**. Press `Ctrl+e`, then `a` to find it in **Agents**.

For a quick start in the focused pane's directory and environment, press
`Ctrl+Alt+p` and search for `codex new tab` or `codex new tab group`.
Both focus the new agent. The second requires tab groups.

| From an agent pane | What you get |
| --- | --- |
| `Ctrl+e`, `d` to duplicate | A new conversation with the same provider |
| `Ctrl+e`, `f` to fork | A new conversation with a provider you choose |

**Both share the original checkout.** Edits affect the same files. To continue
an existing conversation, use [Resume](#return-to-past-work).

In **Configuration…**, set **Agent width (columns)** to 80 or more to
limit line length. Enable **Double Escape** to require two presses within
one second before interrupting an agent. By default, **Agent colors**
[matches Claude and Codex to your theme](../agent-theme-mapping.md).

## Set up a project

A project gives a folder a name you can use across sessions. Yinz also
discovers projects as agents work in Git repositories. It matches checkouts
by Git `origin`. Without an origin it can group local worktrees by their
shared Git directory. SSH checkouts need a matching origin.

Open **Switch current project…** in the palette to choose or add a project.

- **Create new project…** creates a folder under an existing parent and
  initializes a Git repository on `main`. Make an initial commit before
  creating a worktree from that branch.
- **Adopt existing project…** remembers a folder, even one without Git,
  and leaves its files and Git settings alone.

Both offer to open a terminal or agent. Press `Esc` after saving to keep
the project for later. Enter paths on the session host, even if the
focused pane uses SSH. To [launch over SSH](remote.md#launch-a-remote-agent),
choose an existing checkout on the other machine.

### Manage projects from a shell

To register a repository as `storefront`, run these commands in a Yinz
shell at the repository root.

```sh
yinz action project-remember storefront --root "$PWD"
yinz action project-list
```

Use `yinz action project-open storefront` to open a new tab. To label an
existing tab, use `yinz action project-assign storefront --tab-id 2` with
its [stable ID](automation.md#choose-the-session-and-target). The label
lasts for this session and takes precedence in
`yinz agent list --project storefront`. Pane directories stay unchanged.

Other project commands under `yinz action` include `project-rename`,
`project-merge` and `project-forget`.

### Prepare a project environment on Linux

[Bubblewrap](../BUBBLEWRAP.md) lets a primary checkout and its worktrees
share a private home directory. Declare mounts, environment variables,
seed files, setup commands and checks in the primary checkout's
`.yinz/bubblewrap.kdl`. A matching project block in your configuration
directory's `bubblewrap.kdl` replaces that declaration.

Review the declaration. From the project, run `yinz bubblewrap prepare`
to set up and check the environment. Repeat after changes. Add `--bubblewrap`
to `yinz agent spawn` to use the prepared environment. Bubblewrap limits
filesystem access. Agents can still use the network and control Yinz on
the host.

## Find the agent that needs you

Press `Ctrl+e`, then `a` to open **Agents** across sessions on this host.
Search by project, branch, activity or recent reply. Try
`provider:codex state:waiting` for Codex questions or
`project:storefront branch:review-cart` for a specific checkout.
**Agent filters…** lists the available fields.

| In Agents | Action |
| --- | --- |
| `Up` or `Down` | Visit all matching agents. |
| `Tab` or `Shift+Tab` | Cycle through matching agents waiting for input. |
| `Ctrl+Enter` | Focus the selected pane, switching sessions if needed. |
| `Enter` | Open **Agent info** to read the conversation. |

In **Agent info**, use `Tab` to move between search, messages, the prompt
field and actions. Outside text fields, press `?` for shortcuts.

- **Read messages.** Use `[` and `]` to jump between prompts. Press `/` to
  search or `Enter` on an event to read it or inspect a tool group.
  Press `End` on the latest page to follow a live reply. From an older
  search result, choose **Latest / Refresh**.
- **Compose a reply.** Press `p` outside a text field. Paste several
  lines or use `Shift+Enter` where supported. Plain `Enter` sends.
- **Reuse a prompt.** Press `Ctrl+r` in the prompt field to search past
  prompts across agents and sessions sharing the data directory. `Enter`
  replaces your draft with the selected prompt. `Esc` keeps the draft.

**Sending can replace a draft in the agent's terminal.** Check the pane
if someone else is typing. The palette needs a conversation ID to send.
Subagent conversations are read-only. Send follow-ups to the parent.
You can also [answer from a browser or phone](web.md).

Press `d` outside a text field for **Details**. Hook reports take priority
over inferred activity. An idle agent may have failed, so check the reply
or prompt outcome. For supported local Claude and Codex accounts, Details
shows quota usage and reset times. The status bar shows the weekly
percentage **remaining**, shared across panes using that account.

To get a notification when an agent needs input,
[bind the `agent_waiting` hook](plugins.md#respond-to-events).
Press `Alt+a` to jump to the waiting pane and `Alt+u` to return.

## Coordinate workers from a shell

The CLI launches an agent and sends a prompt in separate steps. This
example asks Codex to review a [registered project](#manage-projects-from-a-shell)
named `storefront` with a `main` branch. Run the commands in the same Yinz
shell. From another terminal, specify the session, as in
`yinz --session work agent list`.

### 1. Start a worker

```sh
yinz agent spawn --kind codex --project storefront \
  --branch review-cart --base main --json
```

Your pane keeps focus. By default, `--branch` creates a linked worktree
under `.worktrees/` from the tip of `--base`. To review a feature branch,
commit the changes first and use that branch as the base. Uncommitted
edits stay in the original checkout.

Check the returned branch and directory. Yinz can choose a fresh name
if one is taken. Use `--reuse` to request an existing branch or worktree.

### 2. Check readiness

Replace `terminal_7` throughout with `spawned.pane_id` from the launch.

```sh
yinz agent wait terminal_7 --until idle --timeout 2m --json
```

In `agents[0]`, check that `status_available`, `ready` and `prompt_supported`
are true. If startup stalls, run `yinz agent read terminal_7 --lines 40`
to look for a trust or login dialog. Resolve it in the pane and check
again with `yinz agent status terminal_7 --json`.

### 3. Send a prompt and check the result

Replace `CONVERSATION_ID` with `agents[0].agent.session_id` so the prompt
can only reach this conversation. Choose a unique `--submission` ID for
each prompt and save it before sending.

```sh
yinz agent prompt terminal_7 "Review the cart totals for rounding errors" \
  --conversation CONVERSATION_ID --submission cart-review-1 --wait --json
```

Check `outcome` for success or failure and `message` for the completed
reply. A timeout leaves the agent running. After a timeout, disconnect
or `needs_input` dialog, answer any open question and **wait for the
same submission** to avoid sending the prompt twice.

```sh
yinz agent wait terminal_7 --conversation CONVERSATION_ID \
  --submission cart-review-1 --json
```

Managed Claude Code, Codex, Muse, Pi and Antigravity panes with lifecycle
reports support prompts. Fresh Muse and Antigravity conversations get
their ID on the first turn. Omit `--conversation` for that first prompt.
A busy agent can still accept input to steer a turn or queue a follow-up.
See [provider behavior](../AGENT_CLI.md#readiness-and-identity).

### Track several workers

- **Choose placement.** Add `--new-tab review` for a background tab,
  `--stack-for-ref "$YINZ_PANE_REF"` to group workers beside the caller
  or `--suppressed` to run hidden. Use `agent show` and `agent hide` to
  change visibility.
- **Recover a launch.** Get `server_instance` from
  `yinz agent launch-support --json`. Before spawning, save a unique ID
  like `SERVER_INSTANCE.cart-review` and pass it to `spawn --launch-id`.
  If disconnected, run `yinz agent launch-status SERVER_INSTANCE.cart-review --json`
  with the same ID before starting another worker.
- **Label a task.** Add `--metadata 'task="cart-review"'` at launch.
  `yinz action list-panes --json` includes the metadata.
- **Follow progress.** Submit independent prompts without `--wait` and
  save their IDs. `yinz agent watch --json` streams activity and can resume
  from a cursor. Use `agent wait` for each outcome. Submission records
  have limited space in memory. Save results you need before
  [closing workers](../AGENT_CLI.md#closing-completed-workers).

See the [agent CLI guide](../AGENT_CLI.md) for launch receipts, steering
active work, background tasks and recovery.

## Return to past work

Choose **Archived agents…** in the palette to search past runs, inspect
tool output or **Resume** a conversation in its original directory when
available. In a pane still showing an exited agent, use
`yinz agent restart terminal_7 --session resume` to continue or
`--session fresh` to start over.

Archive queries return JSON. Replace `RUN_ID` with an archive ID from
`runs`. Archive IDs are separate from live conversation IDs.

```sh
yinz agent runs --project storefront
yinz agent history-search 'rounding|precision' --regex --project storefront
yinz agent run RUN_ID
yinz agent predecessors RUN_ID
```

### What gets saved and shared

**Treat the archive as sensitive.** Depending on the provider, it can
contain prompts, replies, tool arguments, output and errors. Tool data
has size limits and redaction can miss secrets. See
[archive details](../AGENT_CLI.md#durable-archives) for paging and recovery.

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
files**, including local secrets and build products. Review the
[cleanup rules](../agentic-development.md#closing-an-exited-agent)
before confirming.
