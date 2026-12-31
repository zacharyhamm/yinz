---
name: yinz-agents
description: Launch, inspect and coordinate Yinz agents with guarded prompts, track outcomes and query archived runs.
---

In a Yinz pane, keep `YINZ_PANE_REF` and run `yinz agent list --json`.
Outside or with stale context, use `yinz list-sessions --short` and
`yinz --session NAME agent list --json`. `YINZ_SESSION_NAME` alone won't work.

## Prepare the provider

Use `agent spawn` for guarded prompts. Detecting or registering a
shell-launched agent won't enable them. Never substitute raw input.

- For Codex, Muse and agy, run `yinz hooks status --agent KIND` on the
  agent host. Install missing hooks with `yinz hooks install --agent KIND`.
  Check agy with `--project-dir WORKTREE`. Explicit `--settings` or
  `--server` disables managed status reporting.
- Managed Claude gets inline hooks. Refresh old installations to avoid
  duplicates. Local Pi gets an extension. Install it on the host for SSH.
- Linux Codex in workspace-write mode needs `--allow-yinz` for the Yinz
  socket. **This also allows internet access.** Verify permission first.

## Launch

Choose the requested provider, model and checkout. Find names with
`yinz action project-list` or replace `--project PROJECT` with `--cwd PATH`.

```sh
yinz agent spawn --kind KIND --project PROJECT --branch TASK_BRANCH --base BASE_REF --json
```

Check `spawned.tab_id`, `cwd` and `branch`. A new worktree starts from
committed `main` unless you specify another base. Name collisions can
change the branch. Use `--reuse` only to share an existing checkout.
`spawned.occupied_by` may miss other workers.

- Spawn preserves focus. Choose `--tab ID`, `--new-tab [NAME]`,
  `--stack-for-ref "$YINZ_PANE_REF"` or automatic placement.
  Tab assignments take precedence in `agent list --project NAME`.
- Launch JSON goes in `--file PATH` or stdin with `--file -`. Flags override
  fields. Managed Codex resumes omit `--permission-mode`.
- Outside linked worktrees use `--allow-outside-worktree`. SSH requires
  that flag, `--remote-host HOST` and an existing absolute remote `--cwd`.
  Omit local project, worktree and branch options.
- To recover a lost launch reply, get `server_instance` from
  `yinz agent launch-support --json` before spawning. Save a unique
  `SERVER_INSTANCE.ID`, pass it to `--launch-id` and query
  `yinz agent launch-status SERVER_INSTANCE.ID --json` after disconnect.
  Check `launch.outcome`, `launch.disposition`, `spawned` and `launch_resources`.
  A pane, tab, branch or worktree can survive a timeout.

## Submit and follow a turn

Replace `terminal_3` with `spawned.pane_id`.

```sh
yinz agent wait terminal_3 --until idle --timeout 2m --json
```

Check `agents[0]` for `status_available`, `prompt_supported` and `ready`.
Use `agents[0].agent.session_id` as the conversation guard. Fresh Muse
and agy need a visible composer. If they lack an ID, omit `--conversation`
once and pin the ID after acknowledgement.

If startup stalls, inspect `yinz agent read terminal_3 --lines 40` and
`yinz agent status terminal_3 --json`. Verify the path and authorization
before granting Codex worktree trust.

**Sending can replace a draft.** Check for human input and dialogs.
At idle after startup, `unconsumed_input` alone allows an authorized
prompt. A busy agent can be ready for steering. Muse may never acknowledge
it. A working agy can merge messages or include a draft. A busy plugin agent
accepts prompts only if its provider declares mid-turn input.

Save a unique submission ID before sending (1–128 ASCII letters, digits,
`.`, `_` or `-`). For parallel workers, omit `--wait` and retain each pane,
conversation and submission ID.

```sh
yinz agent prompt terminal_3 --file prompt.md --conversation CONVERSATION_ID --submission SUBMISSION_ID --wait --json
```

Check `outcome`, `acknowledged`, `turn_id` and `message` even on error.
`submitted` means acknowledged. `completed` means the turn ended. Verify the work.
For Claude with `background: true`, wait separately with `--until idle` and
the same conversation for final text. Idle alone cannot prove task success.

After a timeout, disconnect, manual input or dialog, **wait for the same
submission**. Timeouts never cancel a turn. Only `prompt_delivery: not_sent`
proves no prompt was attempted. Never resend on uncertainty.

```sh
yinz agent wait terminal_3 --submission SUBMISSION_ID --conversation CONVERSATION_ID --timeout 10m --json
```

- For `needs_input`, inspect the dialog and answer only as authorized. Use
  `agent send-keys` with one key per argument, e.g. `Down Enter` or `"Ctrl u"`.
  Wait again by ID. Pane input can interrupt the original prompt wait.
- For `failed`, `interrupted`, `target_changed` or `target_closed`, check
  the target and work before taking further action. An unknown or expired
  submission on a live pane returns `status_unavailable`. Live history holds
  32 recent submissions per pane plus unresolved work. Save results externally.
- To reset an idle conversation, prompt exactly `/clear` for Claude or
  `/new` for Codex or Pi, or a plugin agent's declared reset command. After
  `target_changed`, wait for idle and bind the new ID. After `command_sent` the
  agent reported nothing. Send the next prompt with the old ID. If a later wait
  for it returns `target_changed`, never resend. Wait again with the new ID from
  `agents[0]` in the reply or from `agent status`.

## Recovery and cleanup

Use recovery only for a stale state or unresolved claim after submission
observation fails. Verify the stopped agent and empty composer **in the terminal
UI**. Esc can restore a draft. Screen text cannot distinguish suggestions from
drafts. With only text access ask the user to verify both. Recovery ends
abandoned submissions as interrupted and cannot establish what ran.

```sh
yinz agent recover terminal_3 --conversation CONVERSATION_ID --confirm-empty --json
```

Pass `--conversation ""` only for an agent with no conversation. Add
`--interrupted` only for verified stopped work still marked busy or waiting.
This requires input after the last lifecycle report and three quiet seconds.

For standalone draft discard, get authorization, inspect status and composer,
then wait three seconds without input. Use the original `input_revision`.
Never guess a revision or refresh and retry automatically.

```sh
yinz agent clear-draft terminal_3 --conversation CONVERSATION_ID --input-revision REV --confirm-discard --json
```

This needs `clear_draft_supported: true` in status: a recognized default
Claude, Codex or Pi composer and visible cursor (Pi needs
`PI_HARDWARE_CURSOR=1`), or a plugin agent whose hook reports its composer.
Check for `ok` and `ready: true`. After any other outcome the draft, Yinz's
marker or partial edits can remain. Clear unsupported editors manually.

After saving the result, close an idle worker by its latest completed
submission. This discards unconsumed input and refuses outstanding work.

```sh
yinz agent close-completed terminal_3 --conversation CONVERSATION_ID --submission SUBMISSION_ID --json
```

Keep the branch and worktree until merged or deliberately discarded and
no pane still uses them.

## Archives

Registration needs `agent-service`. Archive queries need `project-store`.
Use archive run IDs from `runs`, distinct from provider conversation IDs.

```sh
yinz agent runs --project work --limit 20 --offset 0
yinz agent run RUN_ID --from-revision 1 --limit 20
yinz agent history-search 'panic|ERROR' --regex --project work
yinz agent predecessors RUN_ID
```

Continue with `next_offset` or `next_revision` while `more` is true. Keep
filters. For one server use both `--host-id HOST` and `--run-session SESSION`
from the run header. Root `--session` only selects the server handling the query.
Narrow truncated searches. Use `--from-revision REVISION --limit 1` for a
retained tool payload. Capture may truncate data or miss secrets.
