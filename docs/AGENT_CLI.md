# Control agents from the command line

Run workers in terminal panes with `yinz agent`. See `yinz agent COMMAND --help`
for flags or [Coding agents and projects](features/agents.md) for the UI.

Inside a pane, Yinz resolves the session from `YINZ_PANE_REF`. Outside,
it can use the sole active session. To choose a session or bypass a stale
reference, run `yinz --session work agent list --json`. `YINZ_SESSION_NAME`
alone won't select one.

## Launch and submit work

[Install the provider and hooks](features/agents.md#set-up-activity-reports)
on the agent host. In a Git repository with a `main` branch, start a worker.

```sh
yinz agent spawn --kind codex --cwd . --branch review-auth --base main --json
```

Check `spawned.cwd` and `spawned.branch`. Name collisions can change the
branch. Use `spawned.pane_id` in place of `terminal_7` throughout.

```sh
yinz agent wait terminal_7 --until idle --timeout 2m --json
```

Check `agents[0]` for `status_available`, `prompt_supported` and `ready`.
If startup stalls, run `yinz agent read terminal_7` and check for a login
or trust dialog. Resolve it in the pane and wait again.

**A prompt can replace a draft.** Check for human input. Replace
`CONVERSATION_ID` with `agents[0].agent.session_id` to guard against a
changed conversation. Choose and save a unique submission ID before sending.

```sh
yinz agent prompt terminal_7 "Review how we handle expired login sessions" \
  --conversation CONVERSATION_ID --submission review-1 --wait --json
```

Read `outcome` and `message` even on error. After a timeout, dialog or
disconnect, [wait for that submission](#outcomes-and-deadlines).
Omit `--wait` to return on acknowledgement and follow several workers at once.

### Provider setup

Guarded prompts support managed Claude Code, Codex, Pi, Muse, Antigravity
(`agy`) and [plugins](#manifest-agent-plugins) with an input contract.
Launch and prompt work without `agent-service` or `project-store`.

User-level `yinz hooks install`, `status` and `uninstall` default to all
builtin hook targets. Project installs and uninstalls default to Claude.
All installs for one agent share a script in the user's home. Uninstalling
from a project keeps it. A user-level uninstall removes it, which stops the
agent's project installs until you install them again.
Pass a custom provider's path each time.

- **Claude Code** gets inline hooks. Refresh older installations with
  `yinz hooks install --agent claude` to prevent duplicates. Keep `yinz`
  on the provider's `PATH`.
- **Codex** verifies hooks at startup. Check `/hooks` for hook trust.
  A linked worktree inherits primary checkout trust unless it has its own
  decision. Verify the displayed path before granting trust.
- **Muse and agy** need verified hooks and a visible composer. Finish
  setup and scroll to the bottom. If the first prompt has no conversation
  ID yet, omit `--conversation` once. Pin the ID after acknowledgement.
- For **agy** project hooks use `yinz hooks install --agent agy --project`
  and `yinz hooks status --agent agy --project-dir PATH`. Reinstall after
  moving the binary. Passing `--server`, `--settings` or disabling hooks
  skips managed status reporting. Without `--agy-status`, completion needs
  the local `GetCascadeTrajectory` API (`ANTIGRAVITY_LS_ADDRESS` and
  `ANTIGRAVITY_CSRF_TOKEN`). A Stop hook alone can't confirm completion.

### Pi

Yinz injects a reporting extension locally. `"hooks": false` skips injection
but leaves installed extensions enabled. For SSH or standalone Pi, run
`yinz hooks install --agent pi` on the agent host. After upgrading Yinz, repeat
the install and run `/reload` in active Pi sessions. For inline reporting,
launch a new Pi process with the upgraded Yinz.
The installer uses `$PI_CODING_AGENT_DIR/extensions` or `~/.pi/agent/extensions`.

Use `--model` and `--effort` (`none` maps to `off`). Extensions handle
permissions, so omit `--permission-mode`. Resume by ID, file or `last`.
At `agent_settled`, extension v11 reports cumulative assistant tokens,
including intermediate tool turns. Input includes cache reads and writes.
Only reads count as cached input. Pi costs are USD estimates. If any
message lacks pricing, the extension omits the session cost. An all-zero
rate table alone cannot confirm free usage. On resume or reload, totals
come from the available session history.

Completion waits for `agent_settled`. Third-party dialogs can go undetected.

### Codex session usage

For API-key and subscription runs, Yinz reads the latest complete
`token_count.info.total_token_usage` from the matching local transcript
when a hook arrives. Each snapshot replaces the previous totals, including
after resume. Cached input and reasoning are already included in input
and output. Subscription quota is separate. API-key runs can report
tokens without quota data.

Codex transcript counts include no session price. Yinz forwards a valid
cost supplied by a hook for the same total. It does not query billing
services or estimate costs from model rates. An absent cost means unknown.

### Run `yinz` from inside a Codex agent

The bridge forwards the pane reference through a shared Codex daemon.
On Linux, `spawn --allow-yinz` lets Codex in workspace-write mode connect
to the Yinz socket. **It also allows internet access.**

## Launch options

Choose `--model`, `--effort` and `--permission-mode` for the provider.
`--resume` accepts an ID or `last`. Omit `--permission-mode` on managed
Codex resumes.

### Choose a checkout

- Use the current directory or `--cwd PATH`. With
  [`--project NAME`](features/agents.md#manage-projects-from-a-shell),
  Yinz uses the project root. Any `--cwd` must resolve inside that root.
- `--branch NAME` creates a linked worktree from `--base REF` (default
  `main`). Commit changes first. `--worktree-dir PATH` overrides the
  project setting or `.worktrees/`.
- `--worktree false` switches branches in place. To use an existing
  primary checkout or a folder outside Git, add `--allow-outside-worktree`.
- `--reuse` allows sharing an existing checkout. Check
  `spawned.occupied_by` for other workers. This best-effort check covers
  only the current session. Repair or prune missing worktrees first.
- `--new-project NAME --destination PATH` creates and remembers an empty
  repository on `main`. Use an unused name and path under an existing
  parent. Omit checkout, SSH, branch, reuse and resume options. If launch
  fails after registration, retry with `--project NAME --allow-outside-worktree`.
- `--remote-host HOST` needs an existing absolute remote `--cwd` and
  `--allow-outside-worktree`. Omit local project, branch and worktree options.
- On Linux, `--bubblewrap` uses a [prepared project environment](BUBBLEWRAP.md).

### Launch files

`--file PATH` reads JSON (`-` for stdin). Flags override file fields.
Files can also set `command`, `args`, `env` and `hooks`. Send prompts
separately. Spawn rejects `prompt` and `reuse_prompt`.

```json
{"command":"/opt/bin/claude","args":[],"branch":"review"}
```

The executable must identify a recognized kind matching any explicit
`kind`. Use a direct executable or shim for managed Codex and Muse.

### Placement

Spawn preserves focus. Automatic placement can choose a roomier tab or
create one. Explicit destinations must fit. Tiled placement can end
fullscreen. `--project` leaves tab assignments unchanged.

| Option | Destination |
| --- | --- |
| `--tab ID` | Existing tab by stable numeric ID, including zero |
| `--new-tab [NAME]` | New unfocused tab |
| `--tab-for-ref "$YINZ_PANE_REF"` | Calling terminal's current tab |
| `--stack-for-ref "$YINZ_PANE_REF"` | One tiled slot shared by the caller's workers |
| `--stack-for terminal_7` | Worker stack for a known controller in this session |
| `--suppressed` | Hidden pane in the current tab or in `--tab ID` |

`--tab`, `--new-tab` and `--suppressed` replace the entire JSON placement
(`tab`, `new_tab` as true or a name, `suppressed`). Omit file placement
for stacks and references.

Repeat `--metadata 'task="review"'` with distinct `KEY=JSON` pairs.
Read [pane metadata](PLUGIN_SDK.md#pane-metadata) with
`yinz action list-panes --json`. The server must advertise `pane-metadata`.

### Suppressed agents

`agent hide TARGET` keeps the process running. `agent show TARGET`
restores a regular pane as tiled without changing focus. Both accept
`--conversation ID` and work on held agents. Check `is_suppressed`
in `list` or `status`.

Hiding an overlay hides its children. One selectable destination must
remain. Showing needs room and restores the overlay's position. Use normal
navigation for hidden modal overlays, pane tabs or stack-list members.

### Recover a launch

Read `server_instance` from `launch-support`. Save the full ID and options
**before** spawning. Launch and submission IDs each accept 1–128 ASCII
letters, digits, dots, underscores and hyphens. Yinz generates omitted IDs.

```sh
yinz agent launch-support --json
yinz agent spawn --kind codex --branch review --launch-id SERVER_INSTANCE.review --json
yinz agent launch-status SERVER_INSTANCE.review --json
```

`launch-support` also lists in `prompt_kinds` the builtin and plugin agent
kinds that accept prompts. Older servers omit the field.

After disconnect, query `launch-status`. An identical launch request
observes the same operation. Changing inputs, including metadata or
environment, can produce `conflict`. Receipts omit environment values.

| `launch.outcome` | What to check |
| --- | --- |
| `pending` | Query again. A server restart can prevent replay. |
| `started` | Check `disposition`. The worker may have closed or restarted. |
| `rejected` | No launch pane or PTY remains. |
| `failed`, `cancelled` | Inspect `reason`, `process` and `resources.cleanup_pending`. |
| `unknown` | Inspect the session. Execution or cleanup is uncertain. |
| `conflict` | This ID belongs to a different request. |

Inspect `spawned` and `launch_resources` before retrying. Remote termination
can remain unconfirmed. Even failed launches can leave branches, worktrees,
tabs or project directories.

## Restart an exited agent

```sh
yinz agent restart terminal_7 --session resume --file failures.txt --json
yinz agent restart terminal_7 --session fresh "Review this branch against main"
```

Restart requires a pane held after exit. Here `--session` chooses how to
restart. `resume` needs the remembered conversation ID and uses the original
directory when available. `fresh` removes session selectors. Both keep
launch flags and execution target. Muse rejects prompts on resume.

`restarted` means accepted. Later startup failures hold the pane with
status 2. Recheck readiness and input revision.

## Readiness and identity

`yinz agent status TARGET --json` reports `agent.state` (`Busy`, `Waiting`,
`Idle` or `Exited`) and `agent.source`.

- `Spawned` and `Registered` can infer activity from screen output.
  `agent register TARGET KIND` records a kind through `agent-service`
  for the session, including renames and live updates.
- `Detected` appears only in `agent list`. Its `Busy` state is a placeholder.
  Registering a shell-launched agent won't enable prompts. Use `agent spawn`.
- `Reported` records provider activity. [OSC 7501](PROGRAM_STATUS.md)
  can override the display. Check the submission outcome for task results.

`status_available` requires matching reports or verified provisional startup.
`prompt_supported` also requires a supported kind, matching live command,
input access and bracketed paste. `readiness` lists checks.
`not_ready_reason` gives one blocker, or null when ready.

| Reason | What to do |
| --- | --- |
| `unmanaged` | Relaunch with `agent spawn`. |
| `prompt_unsupported` | Check process, hooks, conversation, suspension, sync exclusion and bracketed paste. |
| `not_idle` | Check for dialogs, exit or a provider requiring idle. |
| `pending_submission` | [Track the earlier prompt](#unconfirmed-and-held-submissions). |
| `clearing_draft` | Wait for editing and queued writes. |
| `unresolved_turn` | Check the accepted turn by submission ID. Sending again can overlap work. |
| `unconsumed_input` | Check for a person's draft. An explicit prompt can replace it, except during a plugin agent's turn without a safe `clear_key`. |

For missing reports, check `yinz hooks status --agent KIND` on the agent
host. Set `YINZ_HOOK_TRACE=1` for the reporter and match report IDs in
`yinz-log/yinz.log`. Recheck status after updates or pane transfers.
A restart loses live tracking.

For Muse and Codex, `stage=registry` with `outcome=refused` means the hook
skipped forwarding the report. The hook still exits successfully, so
`stage=total` can show `outcome=ok`. The registries are always at
`/tmp/yinz-<uid>/muse` and `/tmp/yinz-<uid>/codex`, regardless of `TMPDIR`.
Before retrying, ask the host administrator to check that you own the
registry directory and that it isn't a symlink.

### Steering a busy agent

A busy builtin agent can be ready. `agent prompt` sends text without
interrupting the turn. Resolve dialogs first. A plugin provider must
[declare mid-turn input](#input-during-a-turn). Without it the agent has
to be idle, and a prompt returns `not_idle`.

| Provider | Mid-turn input |
| --- | --- |
| Claude | Queues text. Repeated text in one turn may lack acknowledgement. |
| Codex | Joins the running turn and acknowledges with its turn ID. |
| Pi | Acknowledges on the running turn and takes up text after current tools. |
| Muse | Joins the running turn without acknowledgement. |
| agy | Queues until turn end. Messages can merge and lose individual acknowledgements. |
| Plugin, `joins` | Joins the running turn and acknowledges with its turn ID. If the turn ends first, follows the turn the agent reports. |
| Plugin, `queued` | Queues until the next turn and acknowledges with that turn's ID when the agent takes it up. |

The CLI can time out after delivery. The web app and palette can return
`steered` with `acknowledged: false`. Check the original submission.

### Prompt text

Supply one text argument, `--file PATH` or `--file -` for stdin.
Prompts accept up to 1 MiB of UTF-8. Yinz converts CRLF to LF, removes
trailing newlines and rejects empty input or control characters other
than tabs and newlines. Claude input drops U+200B and U+202E.

A matching provider report acknowledges a prompt. Yinz matches the
conversation and prompt text, ignoring outer whitespace and any Claude
paste wrapper. It also uses turn IDs for Codex, Muse, Pi and agy, plus
agy's prompt ID.

To reset an idle conversation, submit exactly `/clear` to Claude or
`/new` to Codex or Pi. After `target_changed`, wait for idle and save
the new conversation ID. Other builtin slash commands and Claude or Pi
`!` shell input require deliberate terminal interaction. A plugin agent
resets with the command [it declares](#slash-commands-and-resets), if any.

### Automatic draft replacement

`--preserve-draft` has no effect. At idle, Yinz pastes a space, sends
the provider's `clear_key` and waits 250 ms before delivery, even on
unfamiliar layouts. The key must clear the whole composer. An idle
`unconsumed_input` alone needs no recovery or explicit clearing.

During work, Yinz leaves visibly empty composers alone. Claude gets Ctrl+U
and Ctrl+K to avoid interruption. Codex, Pi and Muse skip unreadable
composers. **A working agy can send its draft with your prompt.**

Yinz cannot read a plugin agent's composer. During its turn, a prompt goes
straight in when all earlier input is known to be consumed. Otherwise Yinz
sends `clear_key` only if the provider declares it safe, and refuses the
prompt as `unconsumed_input` if not.

## Outcomes and deadlines

After `needs_input`, a timeout or a lost connection, wait by ID.
**Timeouts never cancel work.** Answer dialogs only as authorized.

```sh
yinz agent wait terminal_7 --submission review-1 \
  --conversation CONVERSATION_ID --timeout 10m --json
```

`wait` and `prompt` default to 30 seconds, `prompt --wait` to 10 minutes.
`--timeout` accepts 1 ms to 24 h. With `--json` check `outcome`,
`submission_id`, `acknowledged`, `turn_id` and `message`.

| Outcome | Meaning |
| --- | --- |
| `ok` | The query, state wait or key operation succeeded. |
| `submitted` | The provider acknowledged the prompt. |
| `completed` | The acknowledged turn ended normally. Verify the work. |
| `needs_input` | Inspect a question or permission request. |
| `failed`, `interrupted` | Check what ran. Manual input can interrupt `prompt --wait` while the turn continues. |
| `timed_out` | Observation ended. Wait again by ID. |
| `steered` | Sent mid-turn without confirmed acceptance. |
| `command_sent` | A plugin agent's reset command was typed, but no new conversation was reported. Acceptance is unknown. |
| `target_changed`, `target_closed` | The original identity or pane is gone. After a plugin agent's reset, the prompt may have [followed it](#slash-commands-and-resets). |
| `target_not_found`, `not_agent`, `target_exited` | Lookup failed, the pane lacks an agent record or the process exited. |
| `status_unavailable` | Evidence or history is missing. |
| `rejected` | A precondition or validation failed. Inspect `message`. |

Live commands exit 0 for `ok`, `submitted` or `completed` and 1 for other
outcomes. CLI syntax errors print plain stderr and exit 2.

Only `prompt_delivery: not_sent` rules out a delivery attempt. Preparation
may still have edited the composer. `started` marks the first attempt,
even if it failed. Missing evidence leaves delivery unknown.

Yinz retains 32 recent submissions per pane plus unresolved work.
It refuses duplicate IDs while retained. An unknown or expired ID on a
live pane returns `status_unavailable`. Inspect the work before retrying.

### State waits and background work

Use `wait --until` with `busy`, `waiting`, `idle` or `exited`, separately
from `--submission`.
Idle can return the latest completed turn's text, regardless of which
task you sent. For builtin prompt providers, idle also checks readiness,
allowing `unconsumed_input` alone after startup. Queued input can delay
idle until three seconds of quiet.

Claude can complete a prompt while background work continues. Check
`background`. `background_tasks` may be empty when only the registry
reports work. Wait for idle in the same conversation to get a follow-up
answer. A background server can keep the wait pending.

A plugin agent stays `Idle` and can take prompts while
[reported background work](#report-background-work) runs. Idle waits
for that work to end.

Check both parent and worker dialogs. A registry permission wait can
omit worker identity. Lost observation can't establish completion.

### Unconfirmed and held submissions

An **unconfirmed** prompt lost observation before acknowledgement. Wait
on the original ID for a late report.

- Yinz refuses identical text with `unconfirmed_submission`. Different
  text can proceed unless the unconfirmed prompt resets the conversation.
  Text queued during work can repeat. The oldest eligible prompt gets
  the matching acknowledgement.
- After a newer report and three quiet idle seconds without new input or
  background work, the result can settle as `interrupted` (`Unconfirmed:`)
  or `steered` for mid-turn delivery. Inspect the timeline before retrying.
- The web app can discard a named unconfirmed submission when no newer
  prompt awaits acknowledgement. This sends no terminal input.

A **held** prompt waits behind a live delivery or acknowledgement.
Up to eight per pane keep their order and IDs. Each needs more than five
seconds left at release. A failed guard or insufficient time can leave
a prompt unsent (`prompt_delivery: not_sent`). Disconnect drops held
prompts. Retrying a held ID takes over its reply. CLI resets cannot be
held and nothing queues behind a reset.

### Inspect and recover

```sh
yinz agent read terminal_7 --conversation CONVERSATION_ID --lines 80
yinz agent send-keys terminal_7 --conversation CONVERSATION_ID Esc
```

`read` shows the latest 1–100,000 lines (default 80), including output
below a scrolled viewport. It trims outer blank rows. Inspect before
sending keys. Pass one key per argument, e.g. `Down Enter` or `"Ctrl u"`.
After resolving a dialog, wait for the original submission.

Use `recover` only for a stale state or unresolved claim on the same live
agent. **Verify the turn stopped and the composer is empty in the terminal
UI.** Esc can restore a draft. Text alone can't distinguish suggestions
from drafts. With text-only access, ask the user to verify both.

```sh
yinz agent recover terminal_7 --conversation CONVERSATION_ID --confirm-empty
```

Use `--conversation ""` only when the pane reports no conversation.
Recovery requires no active or held submission or in-flight paste.
It sends no input, marks the current revision consumed and ends abandoned
submissions as `interrupted` without verifying work.

Recovery also clears background work whose end was never reported, even
for a provider without prompt input. Verify that the work stopped.

If the stopped agent still reports `Busy` or `Waiting`, add `--interrupted`
to reset it to idle. This requires pane input after the latest lifecycle
report, including worker hooks, followed by three quiet seconds.

### Explicit draft clearing

To discard a draft without submitting, get authorization. Inspect the
terminal and `agent status TARGET --json`. Wait three seconds without
input and use the `input_revision` from that inspection.

```sh
yinz agent clear-draft terminal_7 --conversation CONVERSATION_ID \
  --input-revision REVISION --confirm-discard --json
```

Never guess or refresh a revision to retry. After a conflict, reinspect
and renew authorization. `--interrupted` has the same safeguards as
recovery. Active submissions and background work prevent clearing. So does a
plugin agent that reports idle but [still counts as busy](#input-during-a-turn),
unless you verify that work stopped and add `--interrupted`.

For Claude, Codex and Pi, `clear_draft_supported` requires a recognized
default editor, visible cursor and live viewport. Pi needs
`PI_HARDWARE_CURSOR=1`. Yinz pastes and verifies a marker without Enter,
then sends one Ctrl+C. A visibly empty composer gets no editing input.

For a plugin agent, it requires the provider's `input` settings and a
[composer report](#report-the-composer) from the current conversation.
Yinz always pastes a marker, even after an empty report. It sends the
provider's `clear_key` only once the hook reports a composer that holds the
marker, and succeeds only when the hook then reports that composer empty.

Without support the command is refused and writes nothing. Clear those
editors manually. Check for `ok` and `ready: true`. Any other outcome doesn't
prove the composer empty: the draft, the marker or partial edits can remain.

## Closing completed workers

Save the worker's result before closing it.

```sh
yinz agent close-completed terminal_7 --conversation CONVERSATION_ID \
  --submission review-1 --json
```

The worker must be idle in the same conversation with that submission
latest, acknowledged and completed. Unsent refusals don't count.
Background work, pending controls or effects on other panes block closure.
**Closing discards unconsumed composer input.** The checkout stays in place.

### Closed submission reconciliation

For a confirmed root Claude answer, the server can retain proof across
normal session end or pane closure. It needs a linked transcript boundary,
same-process idle evidence and no intervening input, work or identity
change. Repeat the original wait in the same session.

```sh
yinz --session work agent wait terminal_7 --submission review-1 \
  --conversation CONVERSATION_ID --json
```

A retained completion returns `completed`, `agents: []` and a
[`retained_submission`](../yinz-agent-types/src/control.rs). Match
`server_instance`, `session`, `pane_id`, `kind`, `cwd`, `conversation_id`,
`submission_id`, `turn_id` and `prompt_id` against your target.
The record covers only that past result. The same server keeps up to
1,024 proofs for 24 hours. Absence never establishes success.

## Subscribe to agent lifecycle events

```sh
yinz --session work agent watch --pane terminal_7 --kind codex --json
```

`watch --json` and `events --type agent_lifecycle` emit one JSON object
per line with `event` set to `agent_lifecycle`. Match `payload` by
`pane_id`, `pane_generation`, `conversation_id` and `submission_id`.
Manual and provider-generated turns lack a submission ID. Normalized events
omit prompts, replies, transcripts and raw hooks.

Repeat `--pane`, `--kind`, `--project` or `--lifecycle-type` for alternatives.
Different filters must all match. Project filters use `agent list --project`
rules. Replay preserves original project checks in `projects_resolved_for`.
Resubscribe after external database changes.

| Event | Action |
| --- | --- |
| `needs_input` | Check `wait_reason` for `permission`, `question` or `other`. |
| `controller_question` | Save `question_token`. |
| `submission_acknowledged` | Track the accepted turn. |
| `background_changed` | Check `background`. Idle alone doesn't mean the work ended. |
| `turn_completed`, `turn_failed`, `turn_interrupted` | Check the submission outcome. |
| `observation_uncertain` | Inspect `reason` and `observed_event_type` before acting. |
| `pane_closed`, `pane_replaced`, `conversation_replaced` | Recheck the target. |

### Startup, replay, and loss

1. Apply `snapshot_begin` through `ready` together. Save the cursor
   after `ready`. The snapshot includes current state regardless of
   `--lifecycle-type`.
2. Process live events in server order. Save each cursor after processing.
   `checkpoint` advances filtered streams. Sequence jumps are normal.
3. Reconnect with the same filters and `--cursor`. Replay starts after
   that cursor and ends with `ready`. Deduplicate live events by `host_id`,
   `session`, `server_epoch` and `sequence`. Control and snapshot records
   can share a sequence.
4. On `gap`, reconcile the fresh snapshot before starting work. A restart
   clears history. The journal holds up to 4,096 records or 8 MiB.

Slow readers can disconnect without stopping work. Cursors apply only
to `agent_lifecycle`. Plugin events such as `agent_event` can carry raw
hooks and arrive out of order relative to lifecycle events.

### Controller sequence

`yinz agent capture-controller --pane-ref "$YINZ_PANE_REF" --json` returns
`controller_location`, `closeout_target` and `watch_cursor` for the current
controller turn. Resume with the same session and pane filter. On
`status_unavailable` only `ownership_verified: true` confirms the reference
matched and the pane passed the worker check.

`notify-if-yielded` rechecks the saved fence and question token or
completion input revision. For an explicitly authorized close, use
`closeout-support`, `closeout-snapshot` and `closeout-close --fence JSON`.

## Durable archives

`project-store` serves these JSON queries. Get `RUN_ID` from `runs`.
Provider conversation IDs and submission IDs won't work.

```sh
yinz agent runs --project work
yinz agent run RUN_ID --from-revision 1
yinz agent predecessors RUN_ID
yinz agent history-search 'panic|ERROR' --regex --project work
```

- `runs` lists headers. Continue with `--offset NEXT_OFFSET` and the same
  filters while `more` is true. `cwd` reflects the last report.
- `run` defaults to the newest page. Use `--revision REVISION` for context
  around a hit. To read forward start at `--from-revision 1` and pass
  `next_revision` as `--from-revision` while `more` is true.
- `predecessors` follows recorded links from one run.
- `history-search` checks conversation text and retained tool data. Full
  text search falls back to substrings. `--regex` uses case-sensitive
  Rust regexes with inline flags. The scan checks up to 4,000 entries
  or 8 MiB newest first. If `truncated`, narrow the search.

To filter `runs` or `history-search` to one owner, supply `--host-id` and
`--run-session` from a run header. Root `--session` selects the query server.

### Durable tool history

**Redaction can miss secrets.** Tool reports can omit calls or results.
A request doesn't establish execution. A result can lack a success signal.
Yinz omits binary attachments and never fetches referenced files.

Yinz retains up to 16 KiB of arguments, 64 KiB of output and 8 KiB of
errors per tool entry. Truncated JSON can be invalid. `output_unavailable`
means no body arrived. For `tool.payload_omitted`, read the retained entry
with `yinz agent run RUN_ID --from-revision REVISION --limit 1`.

### Repair missing Claude subagent replies

Run the preview on the owning host and session with `agent-service`
running. Check the report before applying.

```sh
yinz --session work agent history-repair RUN_ID
yinz --session work agent history-repair RUN_ID --apply
```

The CLI reads local Claude subagent transcripts under `CLAUDE_CONFIG_DIR`
(default `~/.claude`). It uses the recorded starting directory, or the
last directory if none was recorded. SSH and Bubblewrap runs are ineligible.

Repeat imports skip known IDs. Concurrent writes can cause conflicts.
Scans cover up to 512 worker files, 128 MiB total, the final 8 MiB per
file and 2 MiB of assistant text. Reasoning and tool payloads stay out.

### Index a large archive

Upgrade servers and Agent plugins that share a database together.
Sessions try to upgrade the conversation index in the background.
Check `yinz-log/yinz.log` if conversations still open slowly.

- `gave up indexing` indicates a temporary resource limit. Free memory
  and start another session to retry.
- `not indexing` means automatic indexing exceeded its time budget.
  Run `yinz data index-archive` on the host that owns the data directory.

Manual indexing requires no session. **Close sessions that share the
database first.** Their writes can fail after five seconds while the
index builds. Interrupting the command leaves the old index intact.

## Provider maintenance

### Cleaning up an older OpenCode installation

Yinz no longer ships OpenCode support. Back up your KDL files and remove
`agent-opencode` aliases, `yinz:agent-opencode` load entries and OpenCode
defaults. Leftover builtin sources cannot register a builtin. Explicit file
plugins and independently registered providers still work. Saved history stays
readable. Old hooks can still send flat reports.

On each local and remote host, back up `opencode/plugin/` and `opencode/plugins/`
under `$XDG_CONFIG_HOME` (default `~/.config`). Inspect `yinz.js` for the
`yinz-opencode-plugin` marker and legacy `hocus.js` for `hocus-opencode-plugin`.
Remove only verified, unmodified generated files. Keep custom hooks and settings.

### Ask a question from a hook

A hook of any agent can offer its question in the
[web timeline](features/web.md#answer-a-question-or-approval-request).
Run this command from the hook and write the question group to its input:

```sh
yinz agent question --kind demo-agent --conversation "$session_id" <<'JSON'
{"questions": [{
  "id": "color",
  "header": "Color",
  "question": "Which color?",
  "options": [{"label": "Red"}, {"label": "Blue", "description": "Cooler"}],
  "multiple": false,
  "custom": true
}]}
JSON
```

Use the kind and conversation ID that the agent's hooks report to Yinz. The web
app shows a question only while the pane runs that agent and conversation.

| Field | Meaning |
| --- | --- |
| `id`, `question` | Required. Each `id` must be unique in the group. |
| `header` | Short title. |
| `options` | Choices with a `label` and an optional `description`. |
| `multiple` | Accept several choices. The default is `false`. |
| `custom` | Accept typed text. The default is `true` without options and `false` with them. |
| `secret` | Hide the typed text in the form. The default is `false`. |

The command waits and then prints one JSON line. It exits with 0 only for an answer:

| Output | Exit status | Meaning |
| --- | --- | --- |
| `{"outcome":"answered","answers":{"color":{"choices":["Blue"],"text":null}}}` | 0 | `choices` holds the chosen labels and `text` the typed answer. |
| `{"outcome":"withdrawn"}` | 1 | The question closed without an answer. |
| `{"outcome":"unavailable","message":"..."}` | 1 | The question was never offered. Ask in the terminal only. |

Incorrect arguments exit with 2. To withdraw a question, for example after an
answer in the terminal, stop the command with any signal. A stopped command
prints nothing. The question also closes when the hook or the pane's process exits.

- Only a process running in the pane can ask, including one inside Bubblewrap.
- A group and its answers can take up to 64 KiB each.
- A pane can have 32 open questions and permission requests.
- Each question takes one answer. Later ones are refused, as are answers for a
  conversation that the pane has left.

In an SSH pane, the question stays open while the connection is down and can be
answered once it is back. If an older Yinz session has the pane, the command
reports `withdrawn` or `unavailable`. Panes started by an older Yinz report
`unavailable`.

Offering a question doesn't change the agent's state, so a busy agent stays
listed as busy. To list it as waiting for an answer, report `Elicitation` before
the command and `ElicitationResult` once it ends, whatever the outcome:

```sh
report() {
  printf '{"hook_event_name":"%s","session_id":"%s","turn_id":"%s"}\n' \
    "$1" "$session_id" "$turn_id" |
    yinz action agent-report --hook-json --kind demo-agent
}

report Elicitation
yinz agent question --kind demo-agent --conversation "$session_id" \
  < question.json > answer.json
report ElicitationResult
```

Use the kind, conversation and turn of the agent's other hooks, and report the
same way as they do. `ElicitationResult` makes the agent busy again. Send it also
if you stop the command, but before the hook that ends the turn.

### Request permission from a hook

A hook of any agent can let the user allow or deny a tool in the
[web timeline](features/web.md#answer-a-question-or-approval-request).
Run `yinz agent permission` from the hook and write the tool's name and its
input to the command:

```sh
yinz agent permission --kind demo-agent --conversation "$session_id" <<'JSON'
{"tool": "Bash", "input": {"command": "cargo test"}}
JSON
```

Both fields are required. `input` can be any JSON value. The web app shows all of
it, so a request over 64 KiB is refused and not shortened. Input that it could not
show exactly is refused as well: an object that repeats a key, or a number that
would be rounded, such as an integer beyond 64 bits. Send such a number as a
string. The `unavailable` message names the key or number.

The command waits and then prints one JSON line. **Run the tool only if it exits
with 0.** Nothing but the user's **Allow once** for this request does that:

| Output | Exit status | Meaning |
| --- | --- | --- |
| `{"outcome":"allowed"}` | 0 | The user allowed this use of the tool. |
| `{"outcome":"denied"}` | 1 | The user denied it. |
| `{"outcome":"withdrawn"}` | 1 | The request closed without a decision. |
| `{"outcome":"unavailable","message":"..."}` | 1 | The request was never offered. Ask in the terminal only. |

The command has no time limit. To set one, or after a decision in the terminal,
stop it with any signal. It then prints nothing and does not exit with 0.

A permission request doesn't change the agent's state either. To list the agent
as waiting for permission, report `PermissionRequest` before the command and
`ElicitationResult` once it ends, whatever the outcome, which makes it busy again.
Use the `report` function from [the question example](#ask-a-question-from-a-hook).

[Questions](#ask-a-question-from-a-hook) and permission requests have the same
rules for the kind and conversation, for who can ask and for SSH panes. They
share the limit of 32 for each pane. If the pane or its SSH connection belongs to
a Yinz version that knows only questions, the request is never shown and the
command reports `withdrawn` or `unavailable`.

If only the session that serves the web app is that old, it can show the request
of a newer session on the same machine but can't decide it. The command keeps
waiting. Restart the session that serves the web app.

Plan approval is available for Claude Code only.

### Manifest agent plugins

Declare an offline provider in [plugin.kdl](PLUGIN_RUNNERS.md#manifest).
This example assumes an executable `runner` beside the manifest.

```kdl
runner "exec"
command "./runner"
agent-provider "./provider.json"
```

Save this [provider definition](../yinz-agent-types/src/provider.rs)
beside it as `provider.json`. The marker identifies the generated file
for updates and removal.

```json
{
  "kind": "demo-agent",
  "executable": "demo-agent",
  "hooks": [{
    "path": "demo/hook.sh",
    "marker": "demo-hook",
    "content": "# demo-hook\n__YINZ_SHELL__ --version\n"
  }],
  "skills": {"base": "config", "path": "demo/skills"}
}
```

```sh
yinz hooks install --agent ./plugin.kdl --dry-run
yinz hooks install --agent ./plugin.kdl
yinz hooks status --agent .
yinz hooks uninstall --agent .
yinz skills install --agent . --dry-run
yinz skills install --agent .
```

Pass the manifest or its directory each time. Yinz reads the JSON
(up to 65,536 bytes) without building or launching the runner. Installing
hooks grants no permissions and leaves session registration separate.

The optional `skills` object names the agent's skills directory. Like hook
files, its `path` is relative without `..`, and its `base` is `config`
(default, `$XDG_CONFIG_HOME` or `~/.config`) or `home`. Without it, pass
`--dest DIR` to `yinz skills install`. `--dest` also overrides a declared
directory. The default and `--agent all` install only for built-in agents.

#### Report session usage

From the agent pane, send cumulative counts for the root conversation. Use
the same kind and `session_id` across turns and resumes. Give a new or forked
conversation its own ID. Manifest and runtime-registered providers can use
their own kind without credentials.

```sh
yinz action agent-report --hook-json --kind demo-agent <<'JSON'
{
  "hook_event_name": "Stop",
  "session_id": "demo-42",
  "session_usage": {
    "input_tokens": 120,
    "output_tokens": 30,
    "total_tokens": 150,
    "cached_input_tokens": 80,
    "reasoning_tokens": 10,
    "cost": {"micros": 12500, "currency": "USD", "estimated": true}
  }
}
JSON
```

Send either `total_tokens` alone or both input and output. Their sum is
the total. A supplied total must match. Include cached tokens in input
and reasoning tokens in output. Each optional subset must fit its parent.
Use unsigned 64-bit JSON integers for all counts and for cost in millionths
of a currency unit (12500 micros is USD 0.0125 here). Supply a three-letter
uppercase currency code and set `estimated` to false for a measured charge.
Omit cost when unpriced. Invalid cost leaves the counts usable.

Read `AgentEvent::session_usage()` from the existing v1 raw hook. Replace
the entire snapshot for that kind and root ID on each valid report, even
when replayed. Never add snapshots. Omitted or null fields are unknown,
while zero is a known value. Missing or invalid snapshots, worker hooks
and hooks without a nonblank session ID leave previous usage unchanged.
A bad report does not prevent a Stop from completing the turn.

#### Claude Code session usage

Claude Code runs with API credentials can report tokens without OAuth or
quota data. A valid root `session_usage` takes precedence, including any
subagent usage already counted by the provider. Otherwise, on Stop,
StopFailure, SessionEnd and resume, the reporting host reads the matching
root JSONL transcript. It counts each completed assistant message ID once
across turns and tool blocks. Input includes cache writes and reads.
`cached_input_tokens` counts reads only. Worker and sidechain rows are excluded.

The fallback requires a complete file of at most 8 MiB named for the session.
A missing or oversized file, an unfinished last line or a size change detected
during the read leaves the previous snapshot unchanged. If the file has
already lost whole records and ends on a complete line, a later report can
replace the snapshot with lower totals and omit the previous cost.
The transcript can lag a hook, so newer responses may appear on a later report.
A new conversation after clear or fork has its own ID.

Standard [Claude hooks](https://code.claude.com/docs/en/hooks) may omit cost.
If a wrapper forwards [status-line](https://code.claude.com/docs/en/statusline)
`cost.total_cost_usd`, Yinz labels it as an estimate in USD. A measured
`session_usage.cost` takes precedence. Yinz leaves your status line alone,
ignores context-window counts and never calculates a bill from token prices.

#### Report the session start

[Background work](#report-background-work) and
[composer](#report-the-composer) reports on hooks that set no state need an
earlier hook that set one. `SessionStart` sets the state (`Idle`) only with
`source` `startup`, `resume`, `fork` or `clear`. Send it to
`yinz action agent-report --hook-json --kind KIND`.

```json
{
  "hook_event_name": "SessionStart",
  "session_id": "CONVERSATION_ID",
  "source": "startup"
}
```

#### Report background work

A plugin agent's hook can report work that continues after its turn, such
as a subagent. Add `background_work` to any root hook JSON that you send to
`yinz action agent-report --hook-json --kind KIND`.

```json
{
  "hook_event_name": "Stop",
  "session_id": "CONVERSATION_ID",
  "turn_id": "TURN_ID",
  "background_work": { "state": "running", "task_ids": ["task-1"] }
}
```

- `running` replaces the previous report. List every task that still runs,
  or omit `task_ids` if you can't identify them. Yinz keeps up to 64 unique
  IDs of at most 256 bytes without control characters. It drops other IDs
  but still counts the work as running.
- `{ "state": "ended" }` reports that all of the work ended.
- Any other state makes the whole hook invalid.

Report `running` on or before `Stop` to leave no idle gap. If the agent will
start another turn to use the result, keep the work `running` until then and
send `ended` on that turn's `UserPromptSubmit` or a later hook in the turn.
An earlier `ended` releases idle waits with the previous turn's message and
allows `close-completed` before the final answer.

To report work that ends without another turn, or a changed task list between
turns, send a hook with a name that Yinz doesn't recognize, such as
`BackgroundWork`. It leaves the agent's state alone and needs an earlier
hook, such as [`SessionStart` with a `source`](#report-the-session-start),
that set one. Hooks without `background_work` leave the last report in place.

Yinz accepts reports only for the pane's current provider and conversation.
It ignores them on worker hooks (`agent_id`) and from Claude, which has its
own tracking. While work runs, idle waits stay pending and `close-completed`
refuses. `agent status` and completed prompts show `background` and
`background_tasks`. The event stream sends `background_changed`.

**Always report the end.** Yinz never expires the work, because that could
close a working pane. It lasts across later turns and live updates until
another report, a new conversation, agent exit or
[`agent recover`](#inspect-and-recover).

#### Report the composer

Yinz can't read a plugin agent's composer on the screen. To support
[`clear-draft`](#explicit-draft-clearing), the agent's hook must report
whether the composer holds anything. Add `composer` to any root hook JSON.

```json
{
  "hook_event_name": "Composer",
  "session_id": "CONVERSATION_ID",
  "composer": { "state": "not_empty", "marker": "yz0123abcd" }
}
```

- `state` is `empty` or `not_empty`. Count attachments and whitespace as
  content.
- `marker` is the last Yinz marker that the hook saw in the composer: exactly
  `yz` and eight lowercase hex digits. Omit it until the hook has seen one.
  Keep sending it after the composer empties, because that report confirms
  the clear.
- **Never send draft text.** Any other key, state or marker format makes the
  whole hook invalid.

Report each change between empty and not empty, and each new marker, also when
the marker is pasted into an existing draft. Send one report when the
conversation starts, after a hook such as
[`SessionStart` with a `source`](#report-the-session-start) that set the
agent's state. Until then `clear_draft_supported` is `false`.

Send these reports on a hook name that Yinz doesn't recognize, such as
`Composer`, without `background_work`. Yinz then doesn't count them as agent
activity. A `composer` field on any other hook is also read, but that hook
still cancels a running clear.

Yinz accepts reports only for the pane's current plugin provider and
conversation. It ignores them on worker hooks (`agent_id`) and from built-in
agents. The last report survives a live update.

#### Input during a turn

The optional `input` object declares how Yinz types prompts. Two of its
settings cover an agent that accepts text while a turn runs:

```json
{
  "kind": "demo-agent",
  "executable": "demo-agent",
  "input": {
    "clear_key": "Ctrl u",
    "mid_turn": "queued",
    "clear_key_mid_turn": true
  }
}
```

| Setting | Meaning |
|---|---|
| `mid_turn` | `joins`: submitted text joins the running turn. `queued`: it waits for the next turn. Omit it if the agent must be idle. |
| `clear_key_mid_turn` | `true` if `clear_key` only empties the composer during a turn and never interrupts it. Default `false`. Requires `mid_turn`. |

The agent must keep its composer usable during the turn, and `submit_key`
must not interrupt it. Its hooks must send `UserPromptSubmit` with the
prompt and a `turn_id` when it takes the text up: the running turn's ID for
`joins`, the new turn's ID for `queued`. For `queued`, Yinz ignores a
submit report under a turn that was already running. An earlier prompt
keeps its own turn and result in both modes.

Without `clear_key_mid_turn`, Yinz never sends `clear_key` during a turn.
It delivers a prompt only when no draft can be in the composer. After a
turn that a person started by typing, it cannot know that, so it refuses
prompts as `unconsumed_input` until the agent is idle. Prompts that Yinz
submitted and dialog answers it sent do not count as a draft. Text whose
delivery ended before `submit_key`, as after a timeout, does. So does a
slash command sent from the web app, because it may leave a menu open.

An agent that reports idle before it takes up a submitted prompt still
counts as busy here until three seconds after its last report, as for an
idle wait. If it already accepted a newer turn, it counts as busy until
that turn ends. A turn can also start while Yinz prepares a prompt for an
idle agent. The same rules then apply, but the space that Yinz pastes first
may already be in the composer. A prompt refused at that point says that
partial input may remain.

A prompt keeps the settings it was sent with, even if the plugin registers
again. Yinz refuses prompts while a question or permission dialog is open,
and does not press `submit_key` if one opens after the paste.

To register a provider at runtime, load a shared plugin with
`permissions "RunCommands"` and send `RegisterAgentProvider` or
`RegisterProjectProvider`. Project providers are runtime-only.
Reload and unload remove that generation's registrations.

#### Slash commands and resets

Yinz pastes prompts to a plugin agent and refuses its slash commands,
unless `input` declares how the agent takes them. Both fields are optional.

| Field | Meaning |
|---|---|
| `slash_commands` | `true` lets the [web app](WEB.md#slash-commands) send `/command arguments`. Yinz types the name, then pastes the arguments with the declared `newline`. |
| `reset_command` | The exact slash command that starts a new conversation in place, such as `/new`. It starts with `/` and a name, and takes up to 128 bytes on one line, without surrounding spaces. |

```json
{
  "kind": "demo-agent",
  "executable": "demo-agent",
  "input": {"slash_commands": true, "reset_command": "/new"}
}
```

Neither uses `paste_prefix`. `yinz agent prompt` accepts the exact reset
command at idle and still refuses other text that starts with a command
prefix. Sending the reset from the web app also needs `slash_commands`.
A reset never runs beside a turn, even if the agent declares
[`mid_turn`](#input-during-a-turn). Yinz refuses it as long as such an agent
counts as busy.

From the CLI, a reset returns `target_changed` when the agent reports a new
conversation or the end of the old one. Without such a report it returns
`command_sent` two seconds after the submit key is delivered, or at the
request's deadline if that is sooner. The CLI exits with 1 for both.

Some agents report a new conversation only with its first prompt. After
`command_sent`, send the next prompt with the old conversation ID. It follows
the agent into the new conversation once, and only a report of that prompt's
own text acknowledges it. Nothing queues behind a reset.

A later `agent wait --submission` for that prompt needs the conversation that
the agent is in now. If it returns `target_changed` for the old ID, do not send
the prompt again. Take the new ID from `agents[0].agent.session_id` in the reply
or from `agent status`, and repeat the wait with it. If `agents` is empty, the
agent has not reported its new conversation yet. If the wait with the new ID also
returns `target_changed`, the prompt did not follow the agent. Inspect the pane.

#### Options in the environment

`launch` declares how the agent takes a model, effort and permission mode.
Use argument templates, environment templates or both for each option.

| Option | Arguments | Environment |
|---|---|---|
| Model | `model_args` | `model_env` |
| Effort | `efforts`, by level | `effort_env`, by level |
| Permission mode | `permissions`, by mode | `permission_env`, by mode |

```json
{
  "kind": "demo-agent",
  "executable": "demo-agent",
  "launch": {
    "model_env": {"DEMO_MODEL": "{value}"},
    "efforts": {"high": ["--think"]},
    "effort_env": {
      "low": {"DEMO_EFFORT": "low"},
      "high": {"DEMO_EFFORT": "high", "DEMO_BUDGET": "32000"}
    },
    "permission_env": {"skip": {"DEMO_APPROVALS": "off"}},
    "permission_descriptions": {"skip": "Runs without asking"}
  }
}
```

An environment template maps variable names to values. `{value}` becomes
the chosen model, level or mode. Launch forms offer every level and mode
that either kind of template declares. Yinz refuses an option with neither.

Yinz sets the variables for new launches and resumes, on this machine and
over SSH. Restarting the pane or restoring its session keeps them.

A chosen option replaces the request's own values for every variable that
the option declares, under any of its choices. With the example above,
`--effort low` also removes a `DEMO_BUDGET` from the request. This includes
assignments in a request's explicit `env` command, but Yinz refuses
`env --split-string` there. Without a choice, the request's values pass
through unchanged.

Each template takes up to 64 variables, with names up to 128 bytes and
values up to 8,192 bytes. Two options cannot declare the same variable.
Yinz also refuses `YINZ_*` and the names that a Bubblewrap environment
sets: `HOME`, `PATH`, `TMPDIR`, `CARGO_TARGET_DIR`, `XDG_RUNTIME_DIR`,
`XDG_CONFIG_HOME`, `XDG_CACHE_HOME` and `XDG_DATA_HOME`. The values are
visible in the pane's command and saved with the session. Do not put
secrets in them.
