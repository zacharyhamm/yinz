# Control agents from the command line

`yinz agent` finds, launches and controls agents in terminal panes. Each target
must be an explicit terminal pane ID, such as `terminal_7` or `7`. Commands never
use the focused pane as an implicit target.

Use `yinz --session development agent ...` to select a session. Without
`--session`, Yinz resolves an inherited `YINZ_PANE_REF` to the caller's current
session, or uses the only active session outside a pane. `--session` is a root
option and belongs before `agent`. `YINZ_SESSION_NAME` alone is not a selector;
missing or stale pane context requires an explicit `--session`.
The separate `agent restart --session MODE` option selects `resume` or `fresh`.

| Command | Result |
| --- | --- |
| `agent list` | Live agents, their identities and their reported states |
| `agent watch --json` | Normalized lifecycle events, with snapshot and resume cursors |
| `agent status TARGET` | State, reporting source, readiness, conversation and run IDs |
| `agent spawn --kind KIND` | Actual pane ID, working directory and branch |
| `agent spawn --kind KIND --suppressed` | Running agent in a hidden pane |
| `agent show TARGET` | Restore the agent without changing focus or switching tabs |
| `agent hide TARGET` | Hide the agent without stopping its process |
| `agent restart TARGET --session MODE [TEXT] [--file PATH]` | Restart an exited agent in the same held pane |
| `agent prompt TARGET TEXT` | Acknowledgement that the agent accepted the prompt |
| `agent prompt TARGET --file PATH --wait` | Outcome of the submitted turn |
| `agent wait TARGET --submission ID` | Original prompt's outcome, including failure, after a timeout or dialog |
| `agent wait TARGET --until idle` | Observation of the requested state |
| `agent read TARGET --lines 80` | Last 80 terminal lines, including internal blank rows |
| `agent clear-draft TARGET --conversation ID --input-revision REV --confirm-discard` | Discard an inspected draft and verify the empty composer |
| `agent recover TARGET --conversation ID --confirm-empty [--interrupted]` | Restore readiness after inspecting and clearing the draft |
| `agent send-keys TARGET Esc` | Deliberate input to the agent's terminal UI |

All commands accept `--json`. Targeted commands except `restart` also accept
`--conversation ID`. Use the conversation ID from `agent status` to require the
same conversation on a later command. A pane ID alone does not preserve identity
between separate commands.

`agent register PANE KIND --json` records an existing pane through `agent-service`.
Registration returns the service's JSON acknowledgement; `--json` also structures
its errors. It does not establish managed prompt readiness or accept a conversation guard.

Registered kinds, and the projects assigned to tabs with `yinz action project-assign`, belong to
the session itself. They follow a rename, a live update and a plugin reload. They end with the
session: a new, recreated or resurrected session with the same name starts without them.

## Reusing past prompts in the Agents panel

In a live agent's detail view, focus the prompt field and press `Ctrl r` to
search every prompt recorded in this data directory, from all sessions and
agents, including those still running. Matching is fuzzy over the whole prompt.
Results rank by match quality, then by most recent use, and identical prompts
appear once. Harness messages such as task notifications are left out.

The current draft becomes the opening search, unless it is over 200 characters.
Enter replaces the draft with the chosen prompt, line breaks included (shown as
`↵`), for editing. Nothing is sent until you press Enter in the prompt field. Esc
returns to the draft unchanged. A prompt only appears once the agent's
`UserPromptSubmit` hook has recorded it.

## Provider quotas in the Agents panel

Open the Agents panel with `Ctrl e a` and select a local Codex or Claude agent.
The detail view shows the local provider account's quota windows, percentage used,
and time until reset. These are account limits, shared by all panes using that
account. They are not per-agent token counts or spending totals.
Compact layouts show the highest window percentage; enlarge the panel to see
the individual windows and reset times.

The panel requests the selected provider once a minute while visible. The server
shares these requests with the status bar and caches Claude results for five
minutes. When Claude rate-limits a usage check, retries back off from 15 minutes
to one hour, or longer if requested by Claude. A failed check keeps the last
successful values and marks them stale with their original age, including after
reopening the panel. Missing limits appear as unavailable; they do not appear as
zero usage. Hiding the panel stops its requests.

The status bar shows the focused local agent's weekly percentage remaining.
Failed refreshes keep that value with a `stale` marker. Until a weekly quota is
available, the bar shows `◔ ?`.

Codex requires an installed CLI with the app-server protocol and a ChatGPT
subscription login. Claude uses its local OAuth credentials. The server's
`CODEX_HOME` and `CLAUDE_CONFIG_DIR` settings select the local accounts. A pane
with a different environment can use a different account. SSH and Bubblewrap
agents do not display the host's local quotas. Other providers and Codex
API-key-only accounts report that subscription quotas are unsupported. Claude
requires OAuth credentials; an API key alone cannot supply these limits.

## Restart an exited agent

```sh
yinz agent restart terminal_7 --session resume "Resolve the rebase conflicts"
yinz agent restart terminal_7 --session fresh "Review this branch against main"
yinz agent restart terminal_7 --session resume --file failures.txt --json
```

The pane must be held after exit. Restart preserves its launch flags, cwd and
target, replaces the original opening prompt, and uses the provider's resume
and prompt grammar. `--session resume` requires the last reported session id;
`--session fresh` removes all session selectors. An absent prompt opens the
agent without an opening task; `--file -` reads one from stdin. Muse refuses
resume with an opening prompt. Unsafe or ambiguous restart arguments are
returned as errors.

The command returns before the agent has started. If the start then fails, for
example because the agent's folder is gone, the pane shows the reason and is held
again with exit status 2.

A prompt can start with `-`, like a Markdown list. Restart and every launch with
an opening prompt then put `--` before it for Claude, Codex, Cursor, Muse and Pi,
unless the launch's own arguments already end the agent's options.

An agent can move to another folder while it works, but a provider can keep the
conversation under the folder that it started in. A pane remembers that folder
through a resume restart and a move to another session, and a saved session
resumes the agent there. A fresh restart forgets it.

The JSON response includes `restarted: {pane_id, session_id, command}`. The
session id is null for fresh launches until the provider reports its new one.
A successful response confirms acceptance for spawning, not provider startup.
The same pane fires `agent_exit` on its next exit. A hook plugin covering it
must close itself to reveal it.

## Launch and submit work

For Codex, Muse, and Antigravity (agy), install Yinz's lifecycle hooks before launching:

```sh
yinz hooks install --agent codex
yinz hooks install --agent muse
yinz hooks install --agent agy
```

For user-level hooks, `install`, `status` and `uninstall` default to `--agent all`.
This covers only built-in hook targets. Use `yinz hooks status --agent codex`
to check just Codex. Project installs and uninstalls default to Claude.

For a custom provider, pass the same source path with `--agent` each time you
install, check or remove hooks. Yinz reads the [manifest](#manifest-agent-plugins)
each time. It does not look up custom
providers by agent kind or remember previous installations.

Install the hooks on the host where the provider runs. If startup reports
`status_unavailable`, inspect the pane and hook status before retrying.
Claude Code launches receive the hooks through the existing launch planner.
Refresh older installed Claude hooks with `yinz hooks install --agent claude`
to prevent duplicate reports alongside the inline hooks, and ensure the current
Yinz binary is on the provider's `PATH`.
Antigravity also supports project hooks with `yinz hooks install --agent agy --project`.
From another directory, check both user and project wiring with
`yinz hooks status --agent agy --project-dir /path/to/worktree`.

Managed AGY launches use `--no-server` and session-only `--settings` for a
[status line command](https://antigravity.google/docs/cli/statusline/).
The status command and lifecycle hooks use the same executable pinned by
`yinz hooks install --agent agy`. Reinstall hooks from the intended binary
after upgrading from a script older than v18 or moving the binary. Check for
`status-command: … --agy-status (current)` in the hook status output.
With AGY CLI 1.6.1, Yinz checks the
submitted prompt in the transcript and waits for a final answer and an idle
status after the last [Stop hook](https://antigravity.google/docs/hooks/?tab=cli).
A Stop handler can continue a turn. Queued input, pending tools, active tasks
and unfinished subagents also prevent completion.

Explicit `--server` or `--settings` arguments and launches with hooks disabled
omit this wiring. Without the status command, completion requires the host-local
`GetCascadeTrajectory` API. Its hooks need `ANTIGRAVITY_LS_ADDRESS` (loopback IP
and port) and `ANTIGRAVITY_CSRF_TOKEN`. If neither source is available, Yinz
cannot confirm completion.

Codex launches reject Claude model aliases such as `haiku`, `sonnet`, and `opus`.
Use `--kind claude` for these aliases. Other model IDs are validated by the configured provider.

On Linux, `--bubblewrap` uses an explicitly prepared project environment.
See [Project Bubblewrap environments](BUBBLEWRAP.md) for configuration, preparation, and authentication.

### Transactional launch identity and observation

Managed CLI, palette, and plugin launches share the host coordinator. The CLI
requires `agent-launch-transaction-v2` before sending its distinct `Launch`
request. No protobuf change is required: the typed request travels through
`AgentControlJson`.

`spawn --launch-id SERVER_INSTANCE.ID` records a caller-chosen operation. Obtain
`server_instance` with `yinz agent launch-support --json`, choose the suffix, and
save the complete identity **before** invoking spawn. IDs accept 1–128 ASCII
letters, digits, `.`, `_`, and `-`. An interactive spawn without an ID generates
one and returns it in `launch.launch_id`. Launch JSON accepts `launch_id`; flags
override file values. A repeat with identical normalized inputs observes the
same operation. Different inputs return `conflict` and preserve its receipt.

```sh
yinz agent launch-support --json
# Save SERVER_INSTANCE.my-task with the original launch configuration.
yinz agent spawn --launch-id SERVER_INSTANCE.my-task --kind codex --cwd /work/issue --stack-for terminal_7 --json
yinz agent launch-status SERVER_INSTANCE.my-task --json
```

`--metadata KEY=JSON` writes an entry to the new pane's
[metadata](PLUGIN_SDK.md#pane-metadata) when Screen places it. The pane is
never visible untagged. The key ends at the first `=`. Repeat the flag for more
keys; a repeated key, an empty key, invalid JSON or a map over the pane limits
is rejected before sending. Entries are part of the request digest, so the same
launch ID with different metadata is a `conflict`; object key order does not
count. The server also answers `rejected` for a map over the pane limits from
other callers, and refuses before placement a map that would overflow the
session budget. Servers that accept metadata list `pane-metadata` in
`launch-support`'s `launch_features`. The CLI refuses to send metadata to a
server that does not, because an older server would drop the entries. Read the
entries back from `yinz action list-panes --json`.

Receipts live in the session's host-scoped persistent plugin-data journal and
include request digest, server incarnation, phase, reason, process state,
placement identity, resource ownership, and independent `cleanup_pending`.
Environment values are hashed with the request and are never written to receipts.
The journal keeps unresolved operations and terminal tombstones. Missing history,
an old incarnation, and unavailable transport never authorize another execution.
A pending launch from a retired server is `unknown`; it is never replayed.

| Receipt outcome | Meaning |
| --- | --- |
| `pending` | Admission, preparation, start, registration, or owned teardown is unresolved. |
| `rejected` | Validation/admission refused execution and no launch pane or PTY remains. |
| `started` | Process start, current usable placement, and identity registration were acknowledged. |
| `failed` | Preparation/start failed; inspect the explicit process and resource facts. |
| `cancelled` | Revocation won or owned teardown finished; process facts distinguish non-execution from confirmed exit. |
| `unknown` | Authoritative execution/history/cleanup could not be recovered. |
| `conflict` | This ID belongs to a different request; the original operation is unchanged. |

`started` is historical: subsequent closure reports `disposition: closed` and
cannot supply a freshly usable worker. Provider conversation and prompt
submission IDs remain separate; a launch alone does not establish readiness or
completion. The response's `acknowledged` still describes prompts only.
An ordinary restart/rerun of the pane also makes the original worker unavailable
through its launch receipt; the replacement does not inherit that launch identity.
Held reservations cannot be rerun before the transaction hands them off.

Screen admits an actual placeholder before checkout materialization. Strict
`--stack-for` assigns the controller's workers one slot in the active tiled layout.
Layout changes move the stack as a unit. Closing its last worker frees the slot.
If automatic layout is off, the tab was manually resized, or no layout fits,
the first worker splits the controller's tiled region. For floating and overlay
controllers, the split uses an available tiled region in the same tab. The
controller keeps its layer and keyboard focus. Subsequent workers join the same
region. Pending placeholders consume pane and geometric capacity. Rejection preserves existing
panes, groups, fullscreen, and keyboard focus, with no Git preparation or provider
execution. It never falls back to another tab; `--new-tab` is the explicit
alternative. Automatic placement retains its separate size/overflow heuristic.
Intentional `--suppressed` launches retain their explicit hidden-pane policy.

After slow checkout, environment, or SSH resolution, Screen revalidates the
incarnations and admitted slot. A one-use permit orders revocation against exec.
A start-winning invalidation remains aborting until the owned late child is
cleaned up; a positive size or copied completion cannot authorize execution.
Started workers remain ordinary panes when their controller later moves/closes.
Local teardown waits for owned process exit off the PTY loop. A remote transport
that acknowledges only sending termination cannot prove remote reaping: its
receipt remains `unknown` with cleanup pending for inspection.
Cleanup removes only owned terminal reservations and proven empty,
incarnation-matching launch-created tabs. Git paths and branches are retained,
including on failure; `git` entries distinguish borrowed, created, and retained
attempt provenance. Destination metadata alone does not imply ownership.

`agent spawn --help` describes every launch option. Recognized kinds are
`muse`, `codex`, `claude`, `cursor`, `qwen`, `gemini`, `aider`, `cline`,
`pi` and `agy`. Recognition does not imply prompt support.
Loaded manifest agent plugins add their own kinds and executable aliases.
Kind names ignore case. Recognized executable aliases, such as `cursor-agent`,
remain valid.

Use `--file PATH` for a JSON launch object, or `--file -` for standard input.
Flags override the corresponding JSON fields. JSON can also specify `command`,
`args`, `env` and `hooks`. The command must identify a recognized agent.
Spawn rejects opening `prompt` and `reuse_prompt` fields. Submit work after readiness.

Recognized custom executables receive the same argument translation and lifecycle
wiring as their canonical kind. `command` preserves the executable path and
overrides the kind's default program; an explicit `kind` must agree with the
recognized executable.

Managed Codex and Muse launches require a directly executable agent or shim.
Interpreter and wrapper forms such as `node /opt/codex.js` or `env FLAG=1 codex`
are rejected; put environment settings in the JSON `env` object instead.
For other indirect launches, `resume` is also rejected when its translation
requires a leading subcommand, such as `"resume":"last"` for Cursor. Use a direct shim,
or supply the complete invocation in `args` and omit `resume`. Raw Codex or Muse
invocations using `hooks: false` follow the same resume restriction and forgo the
managed launcher.

```sh
printf '%s\n' '{"command":"/opt/bin/claude","args":[],"branch":"review"}' \
  | yinz agent spawn --file - --cwd . --json
```

`--project` selects a registered project. `--cwd` selects a directory within that
project, or a local directory when no project is specified.
Without either option, local launches use the current directory.

To create a project and launch its first agent:

```sh
yinz agent spawn --kind codex \
  --new-project my-app --destination ~/projects/my-app --json
```

Supply both `--new-project NAME` and `--destination PATH`, or the JSON fields
`new_project` and `destination`. Flags override JSON fields. The destination is
the exact repository root; relative paths resolve against the CLI's current directory.
Its parent must already exist. The destination must be absent, including symlinks,
and neither the project name nor root may already be registered.
Yinz initializes an empty Git repository on `main`, remembers the project, and
launches the agent in its main checkout. It creates no initial commit or remote.
Placement and keyboard focus follow the same rules as other spawns.

New project launches reject `project`, `cwd`, `remote_host`, `branch`, `base`,
`worktree`, `worktree_dir`, `reuse` and `resume`, including values in JSON.
Agent, model, effort, permissions, environment and placement options still apply.
Failures after directory creation retain the directory and report its path and
whether registration succeeded. A launch failure keeps the repository and project.
Inspect them, then retry with `--project NAME --allow-outside-worktree` and the
desired agent options. Yinz does not delete resources automatically.

`--branch` creates a separate worktree by default, based on `main` under `.worktrees/`.
Use `--base` and `--worktree-dir` to override those defaults.
Choose the baseline deliberately when delegating from a feature checkout:
`--base REF` selects the branch or commit the worker should start from.
Uncommitted changes in the orchestrator's checkout are not copied into a new worktree.
`--worktree false` switches the selected checkout instead.
`--model`, `--effort` and `--permission-mode` use the selected agent's supported values.
`--resume` accepts a conversation ID or `last`.

For a linked Codex worktree, Yinz honors its explicit trust decision. A worktree
without a decision inherits trust from a trusted primary checkout. If trust is
absent or explicitly untrusted, Yinz displays the canonical path and asks
`Trust this worktree? [y/N]`. Approval saves trust for
only that worktree. Answer with `y` or `yes`, ignoring case. Empty input, decline,
EOF, or interruption cancels the launch.

Read a fresh pane that remains `Spawned` to check for this prompt. To approve it:

```sh
yinz agent read terminal_7 --lines 30 --json
yinz agent send-keys terminal_7 y Enter --json
yinz agent wait terminal_7 --until idle --timeout 2m --json
```

Wait for `ready:true` before submitting a prompt. Approval continues startup
through the Codex bridge and its hook verification. Configuration errors or a
concurrent trust change stop the launch. Inspect the diagnostic and retry.
Explicit standalone Codex launches retain their existing behavior.

SSH launches use `--remote-host`, an absolute remote `--cwd`, and
`--allow-outside-worktree`. They require an existing remote checkout and reject
local project, branch, and worktree options.

### Suppressed agents

Use `--suppressed` to launch a hidden agent in the current tab.
Add `--tab ID` to select an existing tab. Suppressed launches preserve focus and the visible layout.
`--suppressed` cannot be combined with `--new-tab`.

Launch JSON accepts `"suppressed": true`, optionally with `"tab": ID`.
The default is false. Any CLI placement flag replaces all JSON placement fields.
The running server must confirm transaction support before Yinz sends the launch request.

```sh
yinz agent spawn --kind claude --branch review --suppressed --json
# Use the pane ID returned by spawn in subsequent commands.
yinz agent wait terminal_7 --until idle --json
yinz agent prompt terminal_7 "Review the current diff" --wait --json
yinz agent read terminal_7 --lines 80
yinz agent show terminal_7 --conversation CONVERSATION_ID --json
yinz agent hide terminal_7 --conversation CONVERSATION_ID --json
```

`agent status` and `agent list` include `is_suppressed` in JSON and text output.
Hidden agents use the existing prompt, wait, read, send-keys, recovery, restart, and lifecycle paths.
Suppression changes visibility only. Checkout policy, provider behavior, and session lifetime remain the same.

`show` restores a regular pane as tiled in its owning tab. It preserves focus and the active tab.
If the tab has no room, `show` returns `rejected` and leaves the running pane suppressed.

For an overlay, `show` retains its kind and coordinates.
Both `show` and `hide` affect the entire overlay container, including all multipane children.
For a hidden modal overlay, `show` returns `rejected` because restoration would change focus.
Use normal overlay navigation to restore a hidden modal.

For a suppressed pane-tab member or hidden stack-list member, `show` returns `rejected` without changing the group or focus.
Use pane-tab or stack navigation to select these agents.

Repeated show or hide requests succeed when the pane is already in the requested state, including `show` for an already visible modal.
Both commands also work for held agents after exit and accept `--conversation` and `--json`.

`hide` returns `rejected` if no selectable destination remains in the session.
Other children of the same overlay container do not count as destinations because they are hidden together.

### Pi

Yinz supports the interactive Pi 1.0.0 CLI. Local launches automatically load a
reporting extension from Yinz's data directory. The launch fails if Yinz cannot
write that extension. `hooks: false` suppresses this injected extension. It does
not disable extensions you installed in Pi.

For Pi processes started outside Yinz, install the same extension:

```sh
yinz hooks install --agent pi
yinz hooks status --agent pi
```

The installer uses `$PI_CODING_AGENT_DIR/extensions`, or
`~/.pi/agent/extensions` when that variable is unset or empty. Installation is
user-level only. Use `yinz hooks uninstall --agent pi` to remove it.
Installed and injected copies share one reporter, including after `/reload`.

Pi supports `--model` and these `--effort` values: `none`, `minimal`, `low`,
`medium`, `high`, `xhigh`, and `max`. Yinz translates `none` to Pi's `off`.
Pi controls permissions through extensions, so Yinz rejects `--permission-mode`.
Agent launches can include a positional opening prompt. With `agent spawn`, wait
for readiness and then use `agent prompt`.

`--resume last` maps to Pi's `--continue`. Other resume values use `--session`
and can name a session ID or file. Agent archive resumes use the same launch path.
Restart removes opening prompts and session selectors while preserving supported
launch options. It rejects print, JSON, RPC, and ambiguous command arguments.

Pi prompt acknowledgement requires the conversation, prompt fingerprint, and
turn ID to match. Completion waits for `agent_settled`. A final assistant error
or abort produces `failed` or `interrupted`. Blocking extension UI prompts report
`waiting`. Yinz cannot observe invisible waits inside third-party extensions.

`agent prompt TARGET /new` starts a new Pi conversation. Other slash commands and
`!` shell input require deliberate terminal input through `agent send-keys`.

SSH launches require Pi and Yinz's hooks to be installed on the remote machine.
Yinz removes its local extension argument and preserves user extension arguments.

### Run `yinz` from inside a Codex agent

Codex runs shell commands in its shared daemon rather than in the pane. Yinz's
Codex bridge passes the pane's `YINZ_SESSION_NAME`, `YINZ_PANE_ID` and
`YINZ_PANE_REF` to each conversation it opens, so `yinz agent` and
`yinz action context` inside Codex find the session and the calling pane
without `--session`.

Codex's Linux sandbox blocks Unix socket connections unless the sandbox has
network access. A Codex agent in a sandboxed mode, such as the default
`workspace-write` or `--permission-mode on-request`, cannot reach Yinz. Spawn a
Codex orchestrator with `--allow-yinz`, which adds
`-c sandbox_workspace_write.network_access=true` and also allows internet access,
or with `--permission-mode skip`. Without either, Yinz commands report that the
connection was not permitted, and `list-sessions` marks sessions `UNREACHABLE`.

```sh
yinz agent spawn --kind codex --permission-mode on-request --allow-yinz \
  --cwd . --branch orchestrate --json
```

1. Launch an agent in a separate worktree:

   ```sh
   yinz --session development agent spawn \
     --kind codex --cwd . --branch review-auth --base main --json
   ```

   Read `spawned.pane_id`, `spawned.branch` and `spawned.cwd` from the response.
   A branch collision can change the requested branch name. `--reuse` permits an
   existing checkout. If Git still lists a worktree for the branch but its folder
   is missing, the launch is refused before it opens a pane. Restore the folder or
   run `git worktree prune`. `--allow-outside-worktree` permits a launch outside a
   linked Git worktree. Launches use the existing agent launch planner.
   Status retains the launch branch when known. It does not probe Git for later
   branch changes.

   A failed spawn can still have created resources. Inspect `launch_resources`
   and `spawned` in its response before retrying; `spawned` identifies a pane
   when one exists. `launch_resources` retains `cwd`, `branch`, `requested_branch`,
   and `reused` when known. Failed Git operations may report an attempted path or
   branch that was not fully created; inspect it first. Reconcile the reported resources
   before creating another worker.

2. Wait for lifecycle reports to confirm that the agent is idle:

   ```sh
   yinz --session development agent wait terminal_7 --until idle --timeout 30s --json
   ```

   A successful spawn does not establish readiness. Startup, authentication or
   an initial question can prevent the agent from becoming ready.
   The wait response already includes status in `agents`. Check `ready`,
   `status_available` and `prompt_supported`, and keep `agent.session_id` for the
   conversation guard. A separate `status` command is only needed for a fresh
   observation.

3. Submit the task and wait for its outcome:

   ```sh
   yinz --session development agent prompt terminal_7 \
     --file review-request.md --conversation CONVERSATION_ID \
     --submission SUBMISSION_ID --wait --timeout 10m --json
   ```

   Replace the placeholders with the reported conversation and a unique submission
   ID for this prompt. Fresh Muse and AGY panes bind on the first turn, so
   omit that guard for the first prompt only. Use `message` from a completed
   response as the answer. `agent read` is for terminal diagnostics or missing
   output, rather than a required step after every successful prompt.

   After `needs_input`, inspect the dialog with `agent read` and answer with
   `agent send-keys` within the user's authorization. Then wait for the same
   submission as described below. This preserves its success or failure outcome.

Direct text and standard input use the same submission path:

```sh
yinz agent prompt terminal_7 "Review the current diff"
git diff | yinz agent prompt terminal_7 --file - --wait --json
```

Prompts must contain UTF-8 text and fit within 1 MiB. Yinz converts CRLF line
endings to LF and removes trailing newlines before submission. It preserves
other spaces and internal newlines. Terminal control characters are rejected,
except tabs and newlines.
For Claude, Yinz removes U+200B (zero-width space) and U+202E (right-to-left
override) before pasting. All other characters, including emoji joiners, remain
unchanged. Text that becomes empty is rejected. Codex text is not normalized this way.
`prompt` accepts task text, exact Claude `/clear`, and exact Codex or Pi `/new`.
It rejects other `/` commands, including `/exit`, and Claude and Pi `!` shell input.
Use `agent send-keys` for command input that does not produce prompt acknowledgement.

## Readiness and identity

The state vocabulary is `busy`, `waiting`, `idle` and `exited`. Reporting sources
distinguish launch metadata (`Spawned`), manual registration (`Registered`) and
agent reports (`Reported`). JSON retains these existing state and source names.

Agent info and the status bar read the same pane state. Without agent reports,
the agent service samples screen activity every five seconds and publishes inferred
busy/idle changes to that record, preserving its `Spawned` or `Registered` source.
Agent reports take precedence over inferred activity. Inferred state alone does not
establish prompt readiness.

Status includes `status_available`, `ready`, `prompt_supported` and
`not_ready_reason`. List and status expose the reason in JSON and text output.
When several conditions block readiness, the first matching reason applies:

| Reason | Meaning |
| --- | --- |
| `prompt_unsupported` | Lifecycle, process or terminal evidence does not permit prompt submission |
| `not_idle` | The agent is waiting or exited, or it is a busy agent from a plugin provider. Built-in agents stay ready while busy |
| `pending_submission` | An earlier submission still owns the input and has not been acknowledged. A prompt sent now waits behind a live submission; an unconfirmed one does not block different text (see [Unconfirmed and held submissions](#unconfirmed-and-held-submissions)) |
| `clearing_draft` | Draft clearing owns the composer until verification or queued writes finish |
| `unresolved_turn` | The agent is idle, but an accepted turn ended without a confirmed outcome. A prompt is still accepted, and starting its turn clears the record of an interrupted one. Otherwise recover after the agent has stopped and its draft is empty |
| `unconsumed_input` | Input consumption is unknown. An explicit prompt clears it before delivery, and `close-completed` discards it; neither needs recovery |

A ready agent has no reason (`null` in JSON). Older responses without the field
decode with no reason. An exited agent normally reports `prompt_unsupported`
because a live process is required.

The additive `readiness` object records every capability check from the same
screen-thread observation. Older servers omit it. Text output lists all failed
checks as `readiness_failures`, even when one failure masks another:

| Evidence | Interpretation |
| --- | --- |
| `kind_supported` | The provider supports guarded prompt input |
| `reported`, `lifecycle_matches` | A reported agent has a lifecycle for its current kind and conversation |
| `lifecycle_kind`, `lifecycle_session_id` | Null means no lifecycle. Different values identify a stale lifecycle |
| `provisional_lifecycle` | Muse or AGY has verified startup hooks but no conversation yet |
| `held`, `exited`, `agent_exited`, `suspended` | Each must be false for prompt input |
| `sync_active`, `excluded_from_sync` | Input is disabled only when both are true |
| `command_present`, `command_kind`, `process_matches` | The stored command must identify the reported provider. Foreground detection alone is insufficient |
| `bracketed_paste` | The terminal grid has bracketed paste enabled |
| `last_report_age_ms` | Time since the lifecycle last received a hook, including worker and stateless hooks. This does not prove completion |

For example, `lifecycle_missing, command_mismatch` identifies two independent
failures. Restoring hooks alone will not make that pane promptable. An agent
launched inside a shell needs a managed launch with `agent spawn`.

`send-keys` does not require bracketed paste. It still requires process and
lifecycle evidence, except for supported startup dialog handling.

To investigate missing or stale tracking:

1. Save `yinz --session SESSION agent list --json` and
   `yinz --session SESSION action list-panes --all --json` before recovery.
2. Run `yinz hooks status --agent AGENT_OR_PLUGIN` on the agent's host in its
   project directory. Supply the built-in name or the path to the custom plugin
   used for installation. For Codex, also inspect hook trust with `/hooks`.
3. Record the binary versions, session, pane reference, conversation ID, and time.
   Save provider hook logs and the visible dialog or composer state.
4. In a disposable reproduction, set `YINZ_HOOK_TRACE=1` in the reporter's
   environment. Preserve `${TMPDIR:-/tmp}/yinz-$(id -u)/yinz-log/yinz.log`
   before restarting. The log is bounded and can contain reports from other sessions.
5. Match report IDs through transport, `screen_queue`, `state`, and `lifecycle`
   stages. With debug logging enabled, lifecycle entries identify creation,
   removal reasons, and the affected kind and conversation.

A restart discards in-memory lifecycle and submission records. A fresh parent
hook can restore lifecycle tracking, but it does not necessarily prove that
terminal input was consumed. Never infer readiness from a saved `Reported` record.
Codex's managed launcher can verify hooks and announce an idle selected
conversation before the first turn. Failed verification leaves it untracked.

A live session update keeps each pane's process, so it carries lifecycle and
submission tracking as warp does. The replacement server restores tracking only
when it was captured from the live source server for the same pane, and the
pane still runs that agent kind and conversation. An idle agent therefore stays
promptable without a fresh hook. The source defers hooks while it prepares and
releases its panes. Once it gives up the session name, it hands every hook it
acknowledged to the replacement, then refuses later ones. The replacement
applies those hooks, then its own, after the update finishes. A refused or
unconnectable hook retries within its normal one-second deadline while the
update moves the session name. Tracking travels only when the source, the
coordinator and the replacement all support this handoff. Otherwise the
replacement waits for a fresh hook, as after a restart. A prompt
submission that is still unresolved when the source captures it is recorded as
`TargetChanged`, as warp does. A rollback keeps tracking only while the source
still holds the public session name, because it then receives and replays
every hook. A rollback after the source gave up that name, a cold recovery
after the source died, a restart or a resurrection carries no lifecycle
tracking.

For a suspected false `Waiting` state, collect the permission request's
`permission_mode` and `approvals_reviewer`, then the following tool-progress
events. The Codex reporter already reads a missing reviewer from the matching
turn context in a verified transcript. It scans up to 64 MiB backwards in
4 MiB windows, independently of the assistant-message tail. Missing identity,
unavailable transcripts, oversized records, or a context outside that budget
leave the reviewer unknown. Requests without known automatic approval evidence
still report a human wait. Confirm the visible dialog before sending any answer. A long hook
silence alone does not mean a person is needed or that the agent has finished.

A launch marker or a manual registration cannot establish lifecycle readiness. Missing
reports produce `status_unavailable`, rather than an inferred idle state.

Before the first turn, Codex startup checks the selected conversation's idle
state and hook capability. Fresh Muse and AGY panes can verify hook wiring
before a conversation exists. Yinz also checks for a visible composer with
the cursor after `❯ ` (Muse) or `> ` (AGY 1.6.1). Setup dialogs, hidden
cursors, scrolled views and unknown layouts remain unready. Yinz never
changes workspace trust automatically.

If the startup report has no session ID, the first matching submit binds the
conversation. Use `--conversation` after that first acknowledgement.

Prompt submission supports Claude Code, Codex, Muse, Pi, and Antigravity (agy) integrations with
lifecycle hooks. The terminal must support bracketed paste. Prompt submission
and key input require a verified agent command pane. An agent started manually
inside a shell can appear in listings without satisfying that requirement.

Use `ready` to decide whether a text prompt can be submitted; activity and readiness
are independent. Claude, Codex, Pi, Muse and agy can be `busy` and `ready`: their
prompt editors stay usable during a turn, so a prompt sent then *steers* the agent.
Agents from plugin providers must be idle. Steering uses bracketed paste and Enter
without interrupting work, and the agent decides when to take the text up:

| Agent | Text entered during a turn | Acknowledgement |
| --- | --- | --- |
| Claude | Queued, taken up during or after the turn | When Claude takes it up. A repeat of the same text in one turn is not acknowledged |
| Codex | Joins the running turn | At once, with the running turn's ID |
| Pi | Joins the running turn after the current response's tools | At once, with the running turn's ID. Requires the current reporting extension |
| Muse | Joins the running turn | None |
| agy | Queued until the turn ends. Several queued messages become one | Only for a single queued message |

An open dialog replaces the prompt editor, so a prompt sent then is refused with
nothing written. A waiting agent whose empty editor is still on screen accepts
prompts. Yinz checks again before Enter, so a dialog that opens after the text was
typed is not answered.

An existing draft is replaced without interrupting the turn. Yinz sends nothing to
clear an editor that is visibly empty, and no clear key to a working Codex, Pi or Muse
whose editor it cannot read. A working Claude never receives Ctrl-C, which
interrupts its turn even over a draft; Yinz sends Ctrl-U and Ctrl-K until the draft is
gone, for up to about 128 lines on each side of the cursor. Codex, Pi and Muse receive
their clear key behind a pasted space. agy receives no clear key, so a draft in its
editor is sent together with the prompt.

A prompt sent while an earlier one is still being cleared, pasted or submitted is
held for those few seconds and then admitted through the same checks. Prompts
already submitted to a working agent hold nothing back, even with identical text.

`agent prompt` waits for the acknowledgement as before, so a steered prompt can
report `timed_out` although it was delivered; the message says so. The web app and
the command palette instead take `steered` as the answer: the text and Enter were
delivered to a working agent, and `acknowledged` stays false. A later acknowledgement
is still credited to that submission.

The server registers observation before it writes the prompt. Each acknowledged
Claude submission keeps its own identity and result waiter when another prompt is
accepted. Earlier turns and background notifications cannot acknowledge or complete
a later submission. Conversation resets such as `/clear`, recovery, and explicit
draft discard retain their inactivity guards.
Yinz waits for paste delivery, then waits 500 ms for Claude or 100 ms for other
built-in providers before sending Enter. It checks
input ownership and the target again before Enter. For the first Muse or AGY prompt,
it also checks that the cursor remains inside the composer. This delay does not prove
acceptance. Only a matching hook acknowledges the prompt.
Claude can collapse a long or multi-line paste into `<pasted_content>`.
For ordinary instructions, Yinz first types `Follow the instructions in the pasted text: `
so Claude treats the pasted text as instructions.
Inputs that start with `/`, `!` or `#` receive no instruction lead-in.
Acknowledgement, run history and pane titles ignore the lead-in and the wrapper.

Command execution and prompt acknowledgement are separate results.
In the Claude Code 2.1.285 live checks, native `!` shell input executed without a `UserPromptSubmit` hook.
The prompt wait timed out even when the command printed its expected output.
`prompt` now rejects this input before writing to the terminal.
This Claude version treats `#` as ordinary input and does not open a memory editor.

Readiness requires a known consumed input revision that matches the pane's current
revision. Startup reports establish that revision. A matching CLI prompt report
uses the revision captured when Yinz sent the prompt. Manual acceptance alone
cannot prove which input revision it consumed. During Claude activity, a freshly
rendered empty composer can establish steering readiness without consuming that
revision on behalf of an earlier submission. Tool and completion reports do not resolve an unknown revision.
Input revisions restart at zero when the pane's process respawns, including when
scrollback is retained. Input typed after respawn still prevents startup reports
from establishing readiness.

A matching prompt report acknowledges acceptance. Codex and Muse correlation also
requires a provider turn ID. AGY needs both turn and prompt IDs. Pi requires the turn ID generated by its reporting extension. Claude Code can use conversation identity and the
prompt fingerprint when its hooks omit turn IDs. Fingerprints normalize CRLF to
LF and trim outer whitespace before hashing. Internal whitespace remains
significant. This canonicalization does not change the text sent to the terminal.
Pruned hooks retain the same fingerprint. Conflicting input invalidates
the pending operation. An unrelated conversation cannot complete the wait.

## Outcomes and deadlines

Agent state and operation outcome are separate. An idle agent can have finished,
failed or been interrupted. For Claude Code, Codex, Muse, Pi, and Antigravity (agy), `agent wait --until idle`
requires reported idle state and prompt readiness. An agent can report idle before it
takes up text sent during its turn, so unacknowledged text holds the wait until the
agent has been quiet for three seconds. `unconsumed_input` alone does
not hold the wait, because the prompt that follows replaces that input; the reply
still reports the reason. An unpinned Muse or AGY pane without its visible composer
remains pending. For other agents, matching lifecycle reports of idle state
can satisfy the wait even though `ready` and `prompt_supported` remain false. Other state waits observe the
requested state. A state wait does not prove that a particular task completed
successfully.

To continue observing a particular prompt, use its `submission_id`:

```sh
yinz agent wait terminal_7 --submission SUBMISSION_ID \
  --conversation CONVERSATION_ID --timeout 10m --json
```

This returns the original turn's outcome, including `failed` or `interrupted`,
rather than replacing it with `ok` when the agent becomes idle. It can return
`needs_input` while a dialog remains; inspect and answer the dialog deliberately,
then wait with the same submission ID. Use this command after a prompt timeout
or disconnection as well. `--submission` and an explicit `--until` are mutually
exclusive. A submission wait concerns that turn; a separate idle wait can observe
Claude background work and its later notification turns.

`prompt --submission ID` accepts a caller-chosen identifier of 1–128 ASCII letters,
digits, `.`, `_`, or `-`. Choose a unique ID per prompt and save it before sending
when you need to recover from lost command output. Otherwise, the CLI generates
an ID. Responses for admitted prompts carry `submission_id`, and transport errors
echo the client-known ID. For concurrent workers, submit without `--wait`, retain
each pane/conversation/submission triple, and wait on those IDs later.

Responses may also include `prompt_delivery`: `not_sent` proves a finalized
preparation failure never attempted the requested prompt; `started` means a prompt
write was attempted, even if it failed. The first actual write (including a typed
prefix) records `started`, which is never downgraded. Marker and clearing writes
are preparation, not prompt delivery. This evidence is retained with the submission
and returned by `wait --submission`. A missing field means unknown; older textual
claims of non-delivery do not acquire this evidence.

`not_sent` does not prove the composer is empty or that preparation writes have
drained. Before discarding an unsent task, retrieve its exact submission and verify
fresh status for the same pane, session, provider and conversation: idle, no
background work, no `clearing_draft` or `pending_submission`. Inspect the composer
before reuse. The issue lifecycle's explicit `discard-agent` requires an operator
reason and unchanged lifecycle state, verifies the stop itself, and accepts
`confirmedStopped: true` only for a completed worker it cannot observe. It
preserves the failure and status observations and never submits replacement work.

The server retains a recent window of 32 submissions per pane/conversation in memory,
keeping unresolved submissions even when they exceed that window.
Target replacement and server restart discard this live history. Closure can
retain a separately qualified past completion; see [closed submission reconciliation](#closed-submission-reconciliation).
Unknown or expired live IDs return `status_unavailable`; reusing a retained ID for another prompt is refused without
sending input. These IDs are not durable idempotency keys. An unavailable result
does not prove a task never ran, so inspect the work before deciding to resubmit.

| Outcome | Meaning |
| --- | --- |
| `ok` | The query, state wait or deliberate key operation succeeded |
| `submitted` | A matching report acknowledged prompt acceptance |
| `completed` | The acknowledged turn ended normally |
| `needs_input` | A person must answer a question or approve an action |
| `failed` | The agent reported failure, or the requested operation failed |
| `interrupted` | The turn was interrupted or input conflicted with the submission |
| `timed_out` | The observation deadline expired |
| `target_changed` | The original agent or conversation no longer occupies the target |
| `target_closed` | The target pane closed |
| `target_not_found` | The initial lookup found no pane at the requested ID |
| `not_agent` | The initial lookup found a pane without an agent record |
| `target_exited` | The requested agent's process already exited |
| `status_unavailable` | Lifecycle or process evidence is insufficient |
| `rejected` | Preconditions or request validation failed |

An initial lookup without `--conversation` does not imply a target transition.
Conversation pins and pending operations can report `target_changed` or `target_closed` when their target disappears.

`completed` confirms the end of a turn. It does not verify the agent's claims,
code changes or test results. Automatic policy waits do not produce
`needs_input` unless a person must respond. Worker permission requests, questions and
elicitation also produce `needs_input` for their parent conversation. The pane
stays `waiting` until all worker waits clear. Claude then shows `busy` while its
parent turn or task-notification processing is active, or while Claude's session
registry reports background agents, workflows or Bash still running after a
confirmed turn. Prompt replies and status set `background: true` for registry work
or identified notification obligations. Each `agents[i]` status also lists the IDs
of identified tasks still pending in `background_tasks`; the list is empty when none
are pending, including when `background` rests only on the registry. That status list
is the current, authoritative one. A reply's top-level `background_tasks` copies it
only when the reply itself sets `background: true`, and is omitted otherwise, so a
prompt reply whose turn ended with the registry idle can omit it while identified
tasks remain pending. Text output prints the IDs on a `background_tasks:` line.
Older servers omit both fields.

Local interactive Claude also reports permission `waiting` from its guarded session
registry when `status=waiting` and `waitingFor=permission prompt`, before Claude's
delayed permission notification. This includes background-worker dialogs after the
parent turn ends. The generic detail, “approve Claude permission request”, is
session-wide; it cannot identify the exact worker or tool. Automatic evaluation,
including slow automatic allow/deny, remains busy unless there is positive human
input evidence. Dedicated question and elicitation waits keep their own lifetimes.

The local observer polls every 100 ms. Active observations renew every 500 ms;
two seconds of unreadable/unknown registry data releases this overlay, and a
three-second screen lease also bounds loss of the observer or reporting route.
A current guarded read can restore an unchanged dialog after observation recovers.
Release restores the current parent/worker/background aggregate. It does not prove
task completion or composer readiness. Enter alone does not release a registry-owned
dialog; a newer provider publication controls it. Delayed notifications sampled
after approval cannot resurrect the answered dialog. Older or unknown registry
schemas, missing permission reasons, and remote routes retain native hook fallback,
including its notification latency. The recognized reason was inspected in Claude
Code 2.1.319; the fields and reason, rather than the version number, gate support.

For ordinary local interactive Claude Code 2.1.319, successful native asynchronous
Bash and Agent results acquire bounded, process/conversation-scoped obligations
before the launching hook returns. They stay pending across registry idle, short
work completed before the first status read, newer false confirmations, and delayed
notification journals. A structural root task/tool/run identity binds the obligation
to its notification prompt; that prompt's correlated confirmed answer releases it.
When a task finishes while a turn is running, Claude can fold its notification into
that turn as a queued `task-notification` attachment instead of starting a new turn.
The observer accepts only an attachment that descends from the observed turn and
holds exactly one envelope with a task and tool-use ID. The obligation then binds to
that turn, and the turn's own confirmed answer releases it. Monitor events carry no
tool-use ID and are not matched.
The final relevant answer is published before an idle wait returns. The launching
submission retains its own result and text independently. Exact successful local
Bash `TaskStop` instead waits for the cancelling prompt's confirmed answer.

Claude's native root `Stop` hook lists the background work still in flight in
`background_tasks`. When that list, for the newest turn Yinz has accepted, omits an
identified task, the obligation is drained. It settles once Claude's registry has
read idle after that same turn (the turn's confirmation sampled idle, or its
background watch later reported idle) and that turn has stayed the newest for three
seconds. Claude computes registry presence independently of its notification queue
and may defer admitting a queued notification, so one idle reading can precede the
turn of a notification it still owes. That turn's submit within the grace cancels
the drain, as does a later snapshot that lists the task again. Settling this way
records no answer, so an idle wait returns the last confirmed turn's text.

This guarantee covers root-owned launches answered by root task notifications.
Sidechain-owned work, unattributed resumed passes, anonymous hook-declined wakes,
gated GetTask/tool-result delivery, remote/served shells and other unvalidated
shapes retain registry/hook fallback. Missing hooks, failed observation, capacity
limits, process replacement and the 24-hour operational observation budget also
degrade to that fallback; expiry never proves task completion. Pane transfer
preserves the remaining budget and dependent identities. Neither an idle debounce
nor an empty task snapshot alone settles an identified obligation, and a snapshot
from a worker, another process or an older turn never does. Older Claude versions or
unreadable registries retain available hooks and supported positive evidence.
A newer local provider's native startup/resume adopts its process identity even
when the conversation ID stays the same and no new background task launches.
This retires the previous process's observation and input waits without proving
task completion. Pending requests for that process return `target_changed`;
completed submission results remain available. Late reports from the retired
process cannot change the replacement's state or answer. Resuming the same
process retains its available work and person/worker waits.
`wait --until idle` observes the aggregate; completing one prompt does not imply
the pane is idle. See the [pinned adapter mapping](agent-cli-findings/issue-69-s1-adapter-mapping.md)
for input provenance and limits. Per the user's issue split, Agenda yinz #69 closes
when this approved root/local-shell subset merges. Agenda yinz #76 remains open for
the deferred sidechain/resume, anonymous hook-declined wake and alternate-delivery
work.

The default deadline is 30 seconds. `prompt --wait` defaults to 10 minutes.
`--timeout` accepts durations from `1ms` to `24h` and includes acceptance time.
After a prompt timeout, first run the command in the reply to retrieve the
original submission's outcome. It takes the form
`yinz --session SESSION agent wait TARGET --submission ID --conversation CONVERSATION`
and omits `--conversation` when unpinned. A timeout does not cancel work.
Sending another prompt, even with different text, risks overlapping work.
An unacknowledged timeout means acceptance is uncertain. An acknowledged timeout
means the turn was accepted, but Yinz did not observe completion before the deadline.
Failure and interruption messages retain the provider's message when available.
Yinz keeps an unresolved submission claim until lifecycle reports resolve it or
the target changes. An unacknowledged claim also ends when the agent provably
settles past it, when a prompt with different text supersedes it, or when it is
discarded; see [Unconfirmed and held submissions](#unconfirmed-and-held-submissions).
Accepted turns with an uncertain outcome do not block new prompts. Manual
input ends the caller's wait as `interrupted`, but it cannot recall a submission
already in transit. Its claim can remain until the original turn is resolved.
A retry cannot take ownership of that turn's completion. For an acknowledged turn
the reply names `agent wait TARGET --submission ID --conversation ID`; pane input
does not end that wait, which returns the turn's actual outcome. The issue
lifecycle's agent child issues that wait automatically. An unacknowledged
`Stop` cannot resolve the claim by itself. Valid late acknowledgement and
completion can still resolve the original submission.

### Unconfirmed and held submissions

A submission whose observation ended before the agent acknowledged it (timeout,
interruption, write failure or caller disconnect) is *unconfirmed*. Its claim
remains so that a late acceptance of that prompt is credited to it and not to a
newer prompt. It no longer blocks the agent indefinitely:

- **Different text** is admitted at once. The unconfirmed claim is superseded: it
  keeps observing its own late hooks, and its acceptance neither acknowledges nor
  interrupts the newer prompt. An unconfirmed conversation reset is the exception:
  its late acceptance would start another conversation, so every prompt is refused
  behind it, naming it in `unconfirmed_submission`, until it settles or is discarded.
- **Identical text** is refused, because its acceptance could not be told apart.
  Text submitted to a working agent is exempt: agents take it up in order, so the
  oldest matching submission owns each acknowledgement.
  The refusal names the earlier submission in `unconfirmed_submission`. Wait for
  it with `agent wait TARGET --submission ID` before deciding whether to retry.
- **Settling releases it.** Once a report arrives after the claim's last write,
  no input follows that report, and the agent then stays idle with no background
  work for three seconds, the claim is released. Its result becomes `interrupted`
  with a message that starts `Unconfirmed:`. The prompt may still have run without
  a report, so check the timeline before resending. A prompt submitted to a working
  agent ends as `steered` instead. Claude reports Stop before it
  dequeues prompts queued during the turn, which is why idle quiet, not the report
  alone, is required.
- **Discard.** The web app's "Discard unconfirmed submission" action drops one
  identified unconfirmed claim. It writes nothing to the pane and is refused while
  a newer prompt still awaits acknowledgement. `agent recover` also clears
  unconfirmed claims.

A prompt sent while an earlier submission on the same pane is still live (being
cleared, pasted or awaiting acknowledgement) is *held* instead of refused. Held
prompts keep their order, at most 8 per pane, and get a submission receipt;
`submission_status` reports them as `status_unavailable`, unacknowledged, with a
message naming the submission they wait behind. When the earlier prompt is
acknowledged, the next held prompt is admitted with whatever remains of its own
timeout and all checks run again. A held prompt is refused with
`prompt_delivery: not_sent` and nothing written when:

- less than 5 seconds of its timeout remain (prompts with a timeout of 5 seconds
  or less are never held and are refused immediately, as before);
- the earlier prompt leaves a plugin provider's agent busy, or a dialog is open;
- terminal input from a person arrives, since admitting it would clear their text;
- the agent changes, closes or is recovered.

A retry with the same submission ID takes over the held prompt's reply; the earlier
caller is told it was replaced. If the caller disconnects, its held prompts are
dropped unsent. Web slash commands are held like prompts. Conversation resets sent
with `agent prompt` are never held and need an idle agent. No prompt is held
behind a reset, including a web `/clear`, `/new` or `/reset`: it is refused at once.

Codex's bridge observes the final `turn/completed` notification with status `failed`
and reports it through the existing `StopFailure` lifecycle path.
An acknowledged `prompt --wait` returns `failed` with the turn ID and provider message.
The resolved claim is released after any outstanding paste write finishes.
Readiness returns when no newer input blocks it.
Only the selected conversation's current turn can report this failure.
Hidden helper threads, stale or duplicate failures, transient errors and transport
disconnects do not fail the turn.
See the [Codex turn protocol](https://learn.chatgpt.com/docs/app-server#turn-events).

Recovery advice applies only to the same live conversation with unresolved input.
Do not recover a closed, exited or replaced target.
After inspection confirms that the agent stopped and unresolved input remains:

1. Read the pane output and inspect the composer in the terminal UI.
2. Clear any actual draft with deliberate key input. Confirm that the composer is empty.
3. Confirm that status reports the same conversation as idle.
4. Run `yinz agent recover TARGET --conversation ID --confirm-empty`.

Plain terminal text includes ghost suggestions and cannot establish whether the
composer contains a draft. Do not infer a draft from suggestion text or strip
suggestions heuristically. `--confirm-empty` requires deliberate confirmation
through the terminal UI, not an assumption based on `agent read`.
An orchestrator with only text-reading tools must ask the user to verify the
stopped agent and empty composer in the terminal before running recovery. Sending
Esc and immediately asserting `--confirm-empty` does not meet this requirement.

Recovery requires a live supported agent, no active or held submission, and no paste
write in flight. It clears abandoned claims and pending Enter delivery, and
records the current input revision as consumed. It sends no terminal input and
does not acknowledge the old prompt. Any unresolved submissions become `interrupted`,
with task completion explicitly unverified. Inspect their work before submitting a new task.
Pass an empty `--conversation` when the pane reports no session, as a fresh
Muse or AGY pane does before its first turn binds one. Startup dialog keys sent with
`agent send-keys` need no recovery when later output shows the empty composer.
Newer manual input still requires recovery.

Claude reports nothing when Esc interrupts a turn, so its record stays busy.
Esc can restore the interrupted prompt into the composer. Clear that draft first.
After the pane output shows that the agent stopped, add `--interrupted`. It also
accepts a busy or waiting agent, and resets its record to idle. The pane must have
received input, such as Esc, after the agent's last hook, and no hook, including
a subagent's, may have arrived in the 3 seconds since. A waiting agent is always
quiet, so quiet alone cannot show that its dialog is gone, and a hook still on its
way is not overtaken. Plugins then receive an `Interrupt` event for the agent.
Inactive or unavailable permission registry observations describe presentation;
they do not require another cancellation key or restart the recovery quiet proof.
Native hooks, worker hooks and fresh positive permission-wait evidence still
require inspection and deliberate input afterwards. Inspect and verify or clear
the actual composer before confirming recovery; recovery does not verify task completion.
Codex reports its own interrupt and returns to idle. Hooks that the cancelled
turn sends afterwards, such as a tool call finishing, do not make it busy again.
Inspect status and output before deciding what to do next. Requests are never
retried automatically after an uncertain reply.

Exit status is `0` for `ok`, `submitted` and `completed`. Other operation outcomes
return `1`. CLI syntax errors return `2`. With `--json`, inspect `outcome`,
`submission_id`, `acknowledged`, `turn_id` and `message`, plus optional
`retained_submission` for qualified closed-target completion (with no live agents;
see [closed submission reconciliation](#closed-submission-reconciliation)). With `--json`, connection
and local input errors also produce a JSON response on stdout and return `1`.
Malformed CLI arguments still produce plain errors on stderr and return `2`.

`agent read --lines N` returns at most N terminal lines, including output below a
scrolled viewport and output that arrived while the pane was scrolled, which the
pane itself shows only at the bottom. Whitespace-only rows count as blank.
Trailing blank rows do not count toward the limit. Internal blank rows count and
remain in the output.
Leading blank rows in the selected output are removed. Nonblank lines are preserved
verbatim. An entirely blank terminal returns an empty string. The default is 80, and the accepted range is
1–100000. Text and JSON responses contain the same retained content.
Reading does not change the viewport or selection. Ghost suggestions remain visible
and cannot prove that the composer contains a draft or is empty.

When intervention is necessary, inspect the output before sending keys:

```sh
yinz agent read terminal_7 --conversation ID --lines 80
yinz agent send-keys terminal_7 --conversation ID Esc
```

Pass one key per argument. Quote modifiers, such as `"Ctrl u"`. Named keys include
`Esc`, `Enter`, and `Down`. For example, `send-keys TARGET Down Enter` sends two keys.
The aliases `Ctrl+u`, `ctrl-u`, `C-u`, `Escape`, and `Return` are unsupported.

Key input does not imply a new prompt acknowledgement. Use `agent status` or
`agent wait` to observe what happens next. `wait --until` accepts `busy`, `waiting`,
`idle`, and `exited`.

## Subscribe to agent lifecycle events

These commands use the same session socket, subscription protocol, and NDJSON envelope:

```sh
yinz --session work events --event-type agent_lifecycle
yinz --session work agent watch --json
yinz --session work agent watch --pane terminal_7 --kind codex --json
yinz --session work agent watch --project yinz --json
yinz --session work agent watch --cursor "$CURSOR" --json
```

To resolve and observe the invoking controller, use
`yinz agent capture-controller --pane-ref "$YINZ_PANE_REF" --json`.
A verified response includes `controller_location` as `[session, pane_id]`.
An explicit session and positional pane ID can also be supplied for verification.
The server verifies the full reference and returns `closeout_target` and
`watch_cursor` together. Resume with `agent watch --pane terminal_7 --cursor "$CURSOR" --json`
in the same session. Capture requires a current controller turn and excludes lifecycle workers.
On `status_unavailable`, only `ownership_verified: true` confirms that Screen
matched the pane ref and excluded lifecycle workers before turn or cursor capture
failed. A router refusal carries no ownership proof. A ref lookup
error returns `failed`.

Without `--json`, `agent watch` prints the pane, event type, and state.
`events --type` and `events --event-type` are aliases. Each JSON line has this shape:

```json
{"event":"agent_lifecycle","payload":{"schema_version":1,"event_type":"ready","cursor":"..."}}
```

The example omits metadata. Each payload includes `host_id`, `session`,
`server_epoch`, `sequence`, `observed_at_ms`, and `cursor`. Pane records also
include `pane_id`, `pane_generation`, and `pane_sequence`. Identity fields are
`kind`, `conversation_id`, `submission_id`, `turn_id`, and `run_id`.
Unknown identities are null. Human and provider-generated turns have a null
`submission_id`. Claude and AGY prompt identities appear as `provider_prompt_id`.
Tracked-turn uncertainty preserves both provider IDs, the submission ID, and the actual
`outcome`. Submission timeout uncertainty uses that submission's tracked turn. Unknown
provider IDs are null, even when a newer turn exists in the pane.
Pane events and live agent status report `wait_reason` as `question`, `permission`,
or `other` when the wait is classified. Older records can omit this field.
A change between classified waits that need a person emits a fresh `needs_input`.
The stream excludes prompt text, transcripts, final answer text, and raw hook JSON.

Use repeated `--pane`, `--project`, `--kind`, and `--lifecycle-type` filters.
Values within one filter use OR. Different filters use AND. Filters apply only
to normalized lifecycle events. They are not authorization boundaries.
Project filtering uses the assignment and repository rules of `agent list --project`.
Project probes run outside the screen thread. Stale results do not change membership.
Each fact includes `projects_resolved_for`: the projects covered by a current completed
probe, or an empty array while membership is unresolved. If any requested project is
unresolved, matching facts immediately become `observation_uncertain` with reason
`project_membership_unresolved`. The `observed_event_type` field identifies the original
fact. Pane, kind, and lifecycle-type filters apply to that original fact.

These uncertainty records preserve identity, sequence, and cursor. Replay uses the
recorded probe coverage, so historical uncertainty remains explicit after resolution.
Subscribers without project filters receive the original facts. Completed probes restore
normal filtering for subsequent facts, including checkpoints for resolved non-members.
Closure and replacement records retain the previous identity and project membership.
External database changes require resubscription. Shared storage does not
provide cross-session event delivery.

| Event type | Meaning |
| --- | --- |
| `state_changed` | Reported state or agent metadata changed |
| `needs_input` | The agent is Waiting and `wait_needs_a_person` is true |
| `controller_question` | A foreground question hook matched the controller conversation and turn. Carries its `question_token`. |
| `submission_acknowledged` | A provider acknowledged a turn |
| `turn_completed`, `turn_failed`, `turn_interrupted` | A correlated provider report established that outcome |
| `observation_uncertain` | Observation could not establish an outcome |
| `pane_spawned`, `pane_closed`, `pane_replaced` | A pane appeared, disappeared, or started a replacement process |
| `conversation_replaced` | Provider or conversation identity changed, including clearing the record |
| `background_changed` | Claude's background work started or finished after a confirmed turn |
| `project_membership_changed` | A project probe changed membership |

Idle alone does not establish completion. Timeouts, missing confirmations, and
interrupted observation do not establish a failed or interrupted turn. Provider
outcome coverage still depends on the installed hooks and runtime confirmation.
Live correlation retains the same 32-turn window as live submission history;
the separate closed archive is described in [closed submission reconciliation](#closed-submission-reconciliation). Evicting an
unfinished turn produces `observation_uncertain` with reason `turn_tracking_limit`.

### Startup, replay, and loss

A fresh stream starts with `snapshot_begin`, then matching `snapshot` records,
then `ready`. Snapshot records describe current state even when a lifecycle-type
filter excludes `state_changed`. Treat the snapshot as one transaction. Save its
cursor only after `ready`. Live records follow in server application order.
Provider timestamps do not determine this order.

Pass the last processed cursor through `--cursor` with the same filters.
Replay starts strictly after that cursor, then emits `ready` and live records.
The server retains at most 4,096 records and 8 MiB, even without subscribers.
Individual event payloads are limited to 64 KiB. Oversized payloads produce an
explicit `observation_uncertain` record with reason `payload_limit`, regardless of filters.
An oversized snapshot rejects startup. Narrowing filters can exclude that pane.
History exists only in memory. Expired history or a server restart produces
`gap`, followed by a fresh snapshot. A wrong owner, future sequence in the same
epoch, or changed filter set rejects the cursor.

`checkpoint` records advance filtered streams when a fact does not match.
Sequence gaps caused by filters do not indicate loss. Deduplicate replayed facts
by `(host_id, session, server_epoch, sequence)`. Snapshot and control records
share their boundary sequence and are not additional lifecycle facts.

The server sends startup and replay records in bounded batches. A subscriber
that exceeds its buffer or writer queue is disconnected. Reconnect from the last
processed cursor. Ctrl-C, broken stdout, EOF, or process exit removes the
subscription. Subscription loss never cancels agent work.

Existing `events` subscriptions keep their behavior. An empty event-type list
selects the existing plugin events only. Select `agent_lifecycle` explicitly.
Plugin events show a path that is not UTF-8 in the
[readable form that plugins receive](PLUGIN_PROTOCOL.md).
`agent_event` continues to carry raw provider hooks. Mixed subscriptions have no
ordering guarantee between event families. Cursors cover only `agent_lifecycle`.
An older server rejects the unknown family. Upgrade that session before watching.

### Controller sequence

1. Start `agent watch --json` as a managed background command.
2. Wait for `ready` and retain the snapshot identity.
3. Submit a guarded prompt with a chosen submission ID:

   ```sh
   yinz --session work agent prompt terminal_7 --conversation "$CONVERSATION" \
     --submission review-42 --file task.txt --json
   ```

4. Match outcomes by pane generation, conversation, and submission ID.
5. Handle `needs_input` and `observation_uncertain` explicitly.
6. Save each cursor after processing its record.
7. On `gap`, reconcile current state before submitting more work.

One connection watches one session. Use separate streams and cursors for multiple
sessions. A Claude Code Monitor can own the background command where supported.
No particular Monitor API is required. The execution environment must deliver
notifications that wake the controller. Exactly-once controller side effects and
restart-surviving event history are outside this protocol.

Socket permissions are the same as for existing agent commands. Sandboxed Codex
needs the existing `--allow-yinz` launch option when its sandbox blocks access.
That option enables workspace sandbox network access. It is not a narrow read-only
permission. Watch does not change or bypass sandbox settings.

## Durable archives

`agent runs`, `run`, `history-search`, and `predecessors` query `project-store` and
always return JSON. They describe durable archive run IDs, distinct from provider
conversation IDs, turn IDs, and the live submission IDs above.

List pages expose boolean `more` and numeric `next_offset`; continue `agent runs`
with `--offset NEXT_OFFSET`. A run timeline exposes boolean `more` and numeric
`next_revision`; continue `agent run RUN_ID` with `--from-revision NEXT_REVISION`.
Keep the original filters when continuing. `history-search` instead exposes
`truncated`; narrow its query or filters when the returned results are incomplete.
`cwd` in `agent runs` and `agent run` is the folder of the run's last hook. It can
differ from the folder that the conversation started in.

The root `--session NAME` selects the server handling the query, not the archived
records' owner. Use both `--host-id HOST` and `--run-session SESSION` on `runs` or
`history-search` to scope records to one server.

Keyword search remains the default: full-text search runs first, with substring
fallback only when it finds no rows. Add `--regex` for Rust regex syntax:

```sh
yinz agent history-search 'panic|ERROR' --regex --project work
yinz agent history-search '(?i)rollback\s+failed' --regex --run-id RUN_ID
```

Regex matching is case-sensitive. Inline flags such as `(?i)`, `(?m)`, and `(?s)`
control case, line anchors, and matching across newlines. Each complete entry is
matched independently. Anchors refer to the entry unless multiline mode is set.
Surrounding pattern whitespace is significant. Empty patterns, NUL, invalid
syntax, look-around, and backreferences return errors, without keyword fallback.

Patterns are limited to 4 KiB, with 1 MiB limits for compiled regexes and the DFA
cache. Each search scans at most 4,000 candidate rows or 8 MiB of entry text,
newest stored entries first. Entries that exceed the remaining text budget are
not partially matched. These limits bound matching work, not database or network
latency. The existing fetch transport can return one oversized row.

Results retain the maximum of 50 hits. `truncated: true` can mean older entries
remain unsearched, the scope is incomplete, or more hits exist. Narrow the scope
to search further. There are no tuning flags or continuation cursor. Agent's
`agent_history_search` tool accepts the same mode as `"regex": true`.


### Durable tool history

New reports add `tool_call` and `tool_result` entries alongside conversation entries.
There is no historical import or new transcript capture. Automatic summaries still use only conversation entries.
`runs`, `run`, and `history-search` return JSON. `--kind` still selects the provider.

Each tool entry has optional `tool` metadata: `name`, `call_id`, `turn_id`, `worker_id`,
`parent_call_id`, `source_event`, `status`, `duration_ms`, and retained payloads.
Timestamps record receipt time. Status is `requested`, `completed`, `succeeded`,
`failed`, `cancelled`, or `denied`. A request does not prove execution.
`completed` does not prove success. Missing completions and unmatched results remain visible.
Stable worker/call/event identities suppress replay. Events without stable IDs remain separate.
`identity` hashes the original correlation fields. `metadata_truncated` and `metadata_redacted` describe changes to displayed metadata.

`arguments`, `output`, and `error` contain `text`, `format`, `original_bytes`,
`redacted`, `truncated`, and `attachments_omitted`. `format` is `text` or `json`.
Truncated JSON is a preview and may not parse. `output_unavailable` means no output body arrived.
Normal pages omit payload text and set `tool.payload_omitted: true`.
This display omission differs from irreversible capture truncation.
Retrieve one complete retained entry with:

```sh
yinz agent run RUN_ID --from-revision REVISION --limit 1
yinz agent history-search 'exec_command'
yinz agent history-search 'compiler error'
```

Arguments retain at most 16 KiB, output 64 KiB, and errors 8 KiB, including JSON encoding.
The tool object is bounded by 96 KiB. Tool metadata plus searchable text is bounded by 192 KiB.
Local and remote native input is limited to 2 MiB. Broadcasts remain limited to 256 KiB.
Redaction precedes truncation and search text generation. Credential fields, recognized textual
credentials, and private keys are replaced. Binary attachment bodies are omitted.
Yinz does not fetch resources or read files referenced by tool output.
Heuristic redaction cannot identify every secret in arbitrary text. Flags report transformations, not a secret-free guarantee.

Coverage includes events that Yinz receives. Claude can omit rejected calls.
Codex hosted tools lack hooks, and `write_stdin` can complete an earlier command without a new call hook.
Codex completion alone does not establish success. Muse payload limits can prevent hooks from starting.
Pi results during dialogs are archived without changing pane state.
Antigravity uses `step:<stepIdx>` as its call ID and has no documented output body.
Other agents need an adapter that emits the shared hook contract. Executable detection alone does not capture tools.

Upgrade all Agent plugins and servers that share the database together.
The additive `agent_run_entry` v5 schema retains JSON `tool` metadata and adds indexed, nullable `worker_id` and `conversation_turn_id` fields.
Existing entries remain unchanged. Older declarations reject the new column as a removal.
Version 8 adds a conversation page's filters to the index that orders it. On a database with history,
a server that declares it builds the new index in the background. It reads the whole table first,
which blocks nothing, and then replaces the old index. Agent and project features do not wait for
this. Conversations open at the earlier speed until the index is ready.
Writes from all servers wait for the replacement, and a write that waits longer than 5 seconds fails.
The replacement took under 2 seconds for a 12 GB database whose file stayed in the system's file
cache, but its time depends mostly on the number of entries. To keep it short, the server first
checks that it can read the old index within 1 second, because removing that index takes about as
long and cannot be interrupted. If it cannot, it does not start the replacement. A replacement that
takes longer than 3 seconds is undone. In both cases the server keeps the old index, conversations
open at the earlier speed, and `${TMPDIR:-/tmp}/yinz-$(id -u)/yinz-log/yinz.log` says why:

- `gave up indexing`: the server mostly waited, because the computer was busy or had too little free
  memory to cache the file. The next server to start tries again, so free some memory and start
  another session.
- `not indexing`: the file was cached, but the archive has too many entries to index in 3 seconds.
  On a fast workstation that was the case from about 3 million entries. More memory does not help,
  so servers sharing this database do not try again. Index the archive yourself, as follows.

`yinz data index-archive` builds the index without a time limit, in either case. It needs no session
and works on the data directory of this computer, or the one given with `--data-dir`. Building took
1 to 2 seconds per million entries on the same workstation. Until it ends, changes that other
sessions make to shared data fail after 5 seconds, so close those sessions first. On a remote host,
run it there. Interrupting it leaves the old index in place.

Refresh installed adapters on each local or remote agent host:

```sh
yinz hooks install --agent pi
```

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

### Browsing history

The history browser opens the newest 30 conversation entries. Tool traffic does not
consume those slots. Load earlier messages fetches a preceding chronological page;
source timestamps and revisions determine order, while a separate revision watermark
keeps live and recovered messages reachable. Activity between messages expands into
pages of at most 30 tool records under the 30,000-byte archive budget. Oversized tool
records show a marked preview. The raw `agent run` revision paging contract is unchanged.
Worker conversations and tools are available from the Workers picker. Search covers
both parent and worker prose and retained tool payloads and opens the matching context.

```sh
yinz agent history-repair RUN_ID          # read-only preview
yinz agent history-repair RUN_ID --apply  # guarded import through the owning service
```

Select the run's owning server with `--session`. Repair currently reads local Claude
transcripts from the provider's configured root and the folder that the conversation
started in. A run without a recorded start folder uses its last working directory.
Remote and Bubblewrap transcripts require recovery in their original environment.
Only assistant text from verified session/worker records is eligible. Existing text
and revisions are preserved. Stable source IDs make repeated application idempotent;
a concurrent capture or ownership change returns a conflict without retrying the write.
The report includes original timestamps, attribution, and any incomplete scan diagnostics.

Recovery scans at most 512 worker files, 128 MiB total and the final 8 MiB per file,
and retains at most 2 MiB of assistant text. Reasoning and tool payloads are excluded.
Partial tails carry explicit incomplete-content markers. Worker completion and session
recovery also ingest bounded transcript prose to cover message-hook gaps.

## Manifest agent plugins

For offline hook installation, put an `agent-provider` declaration in
`plugin.kdl`. This example assumes an existing runner executable named
`runner` alongside the manifest. It is headless, with no workers, optional
runner capabilities or host grants required. Provider inspection reads the
JSON without launching the program.

```kdl
runner "exec"
command "./runner"
agent-provider "./provider.json"
```

Save the following [AgentProvider](../yinz-agent-types/src/provider.rs) JSON
as `provider.json` in the same directory. This sample hook prints the installed
Yinz version. The marker identifies the file for updates and removal.

```json
{
  "kind": "demo-agent",
  "executable": "demo-agent",
  "hooks": [{
    "path": "demo/hook.sh",
    "marker": "demo-hook",
    "content": "# demo-hook\n__YINZ_SHELL__ --version\n"
  }]
}
```

```sh
yinz hooks install --agent ./plugin.kdl --dry-run
yinz hooks install --agent ./plugin.kdl
yinz hooks status --agent .
yinz hooks uninstall --agent .
```

Here `.` selects the same `./plugin.kdl` through its directory. You can also
repeat `--agent ./plugin.kdl` for status and uninstall. The installer
reads the declared relative path under the [manifest path rules](PLUGIN_RUNNERS.md#manifest).
The JSON file has its own 65,536-byte limit. Read errors, malformed JSON and
invalid provider fields identify the file before any hook is written. Inspection
runs no build, runner or compilation worker and needs no configured runner.

To register a provider in a session, load the plugin with `shared true`, include
`permissions "RunCommands"` in its manifest and send `RegisterAgentProvider` or
`RegisterProjectProvider` from the running plugin. The offline file is optional
and grants no permissions. Installing hooks does not register a provider.
Project providers are runtime-only. Reload and unload remove the generation's
registrations.

Use the Rust SDK Harness to test provider hooks. Verify agent registration in a disposable session before installing hooks.

## Automatic draft replacement

An authorized `agent prompt` also authorizes replacement of a draft. Do not request separate discard permission.
CLI and plugin prompts use the same behavior. No additional flag or recovery command is required.
Automatic clearing captures the input revision internally and does not require three seconds of quiet.
An idle agent's composer is cleared before delivery, even when it is hidden or its layout is unrecognized. A working agent's composer is left alone when it is visibly empty, when it cannot be read (Codex, Pi and Muse), and always for agy.
The legacy `--preserve-draft` flag is accepted but ignored.
Dialogs still prevent prompt delivery, and so does active work for conversation resets and plugin providers; a prompt sent behind a pending submission is held.

The prompt validates all arguments and reserves its submission ID before writing.
It pastes a single space and waits for the write to complete. Then it sends the provider’s clear key, or for a working Claude the keys described in [Readiness and identity](#readiness-and-identity).
After that write completes, it waits 250ms before delivering the requested text.
The space gives the clear key something to remove without adding a random prefix to the prompt. Clearing does not require visual verification.
Providers must bind `clear_key` to clear the whole composer.
One timeout covers clearing and submission. Clearing failures are available through `wait --submission`, with acknowledgement false.
New input, conversation replacement, a dialog, caller disconnection, or writer failure cancels further delivery. So does agent activity for conversation resets and plugin providers.
During preparation, the first run ID may bind from absent to the derived
`<provider>:<already-bound conversation>` (for example `claude:<id>` or `codex:<id>`)
when provider and conversation are unchanged.
The new ID is then pinned: replacement or removal cancels delivery. Other explicit
run ID, provider or conversation changes are rejected. Missing status returns
`status_unavailable` and stops preparation without automatic retry.
`ready` can remain false when Yinz cannot verify the composer. An explicit prompt still clears that input before delivery.
Status and idle waits remain read-only.

## Closing completed workers

`agent close-completed TARGET --conversation ID --submission ID` closes a worker
after its supervisor saved the result. It requires that the conversation is
unchanged, the agent is idle, the submission is the pane's latest and acknowledged
as `completed` (prompts refused with `prompt_delivery: not_sent`, such as held
prompts that were never released, do not count), no background work remains, and no Yinz prompt, wait or
draft-clear operation is in flight. It discards draft or unconsumed composer input
and reports `closed; discarded unconsumed terminal input` in `message`. Each
rejection names the guard that failed. The close also refuses when it would
affect other panes.

## Explicit draft clearing

Use `clear-draft` when you want to discard a draft without submitting a prompt.
Obtain authorization for that standalone discard.
Read status, inspect the composer, and use the exact revision you inspected:

```sh
yinz agent status terminal_7 --json
yinz agent clear-draft terminal_7 --conversation CONVERSATION_ID \
  --input-revision REVISION --confirm-discard --json
yinz agent prompt terminal_7 --conversation CONVERSATION_ID --file prompt.md
```

Run the prompt only after clearing returns `ok` and `ready: true`.
`input_revision` is optional for older servers. An absent revision is unknown, not zero.
`clear_draft_supported` defaults to false when an older server omits it.
It describes the current recognized layout, not a guarantee that verification will succeed.

The command requires three seconds without terminal input. Recent input causes immediate rejection.
A revision conflict requires new inspection and discard authorization. Never refresh the revision and retry automatically.
`--timeout` defaults to `30s`. `--interrupted` confirms that work stopped despite a stale Busy or Waiting report.
Interrupted recovery also requires input after the last lifecycle report and three seconds of quiet.
Background work and active submissions prevent clearing.

| Provider | Recognized layout |
|---|---|
| Claude Code | Default bordered composer with visible cursor. Placeholder text requires distinguishable dim styling. |
| Codex | Default `› ` composer and model footer with visible cursor |
| Pi | Built-in bordered editor with visible cursor (`PI_HARDWARE_CURSOR=1`) |
| Muse, AGY, custom providers/editors | Unsupported. Clear manually and use `recover --confirm-empty`. |

Recognition requires the live viewport and default editing bindings. Scrolled views, hidden cursors, dialogs,
and unfamiliar layouts fail closed. Ambiguous suggestion text, paste labels, attachments, and continuation rows never prove emptiness.
Codex 0.160.0’s fixed placeholder and Claude 2.1.289’s `Try "…"` placeholder require their captured dim style.
Identically spelled typed text remains a draft.
Claude suggestions and Pi's default hidden cursor can therefore prevent verified clearing.
Pi's existing `PI_HARDWARE_CURSOR=1` setting enables cursor verification.

For a nonempty composer, Yinz pastes an inert marker without Enter. After delivery and visible marker verification,
it sends exactly one Ctrl+C. Readiness returns only after a fresh, recognized empty composer remains stable for 250 milliseconds.
An already empty composer receives no editing input.

Human input cancels subsequent stages. Lifecycle changes, replacement, process exit, delivery failure, timeout,
and client disconnection also stop clearing. Queued writes retain ownership until they finish.
Failure can leave a partially cleared draft. Inspect the terminal before manual recovery.
Clearing preserves the conversation and does not verify task completion or promise deletion from provider history.

## Native web access

`yinz --data-dir PATH set-password` sets a hidden, confirmed local web password.
Use `--password-stdin` explicitly for one bounded input line, `--clear` to remove
the password and sessions, or `--revoke-sessions` to rotate the verifier while
keeping the password. These modes are mutually exclusive and always local,
including with `--remote`. See [WEB.md](WEB.md) for installation, enabled config
and login/session smoke checks. Config changes apply at the next session start.
`yinz web status [--https-port PORT]` reports configured versus verified startup
policy, password state, public browser sessions and optional Tailscale diagnostics.
It is local even with `--remote`, honors `--config`/`--config-dir` and `--data-dir`,
and never changes Tailscale configuration. Native bearer login, session, logout
and logout-all are available. The mobile UI, plugin bridge and agent API remain
deferred.

### Closed submission reconciliation

After a positively answered root Claude turn with a linked transcript boundary and
a same-process registry idle observation, the screen can preserve its correlated
completion before a matching normal SessionEnd clears the live record, or at
pane closure. Validated passive permission samples from the same process and
conversation preserve existing claims without establishing completion themselves.
Duplicate SessionEnd, held exit and pane/tab closure keep the frozen proof's
original expiry. An explicit user close, including plugin `PaneTabs Close`, can
remove several related panes; each eligible worker is sampled before any member
is removed. No later input, turn, background activity or identity replacement may
intervene. Resume with the original command and conversation pin:

```sh
yinz --session <session> agent wait terminal_<id> --submission <saved-id> --conversation <saved-conversation> --json
```

An eligible closed-target response has `outcome: "completed"`, `agents: []`,
the original `submission_id`, `turn_id`, `acknowledged` and `prompt_delivery`,
and optional `retained_submission`. The proof contains `server_instance`,
`session`, `pane_id`, `kind`, `cwd`, `conversation_id`, `submission_id`,
`turn_id`, `prompt_id`, `outcome`, `message`, `acknowledged`,
`prompt_delivery`, `answered` and `quiescent`. It proves qualified past
execution ended; it does not report a live available agent or authorize new input.

The separate in-memory closed archive holds at most 1024 records for 24 hours in
the same server incarnation. Eviction, restart, replacement, legacy missing
provenance, interrupted/unknown completion and missing positive quiescence block
reconciliation. These bounds are not a durable event stream or cross-restart
idempotency guarantee. A closed reply without proof preserves its actual cause
and requested ID; it is never success inferred from absence.

A positively observed transcript interruption is saved as `interrupted` for
repeated original-submission waits. It cannot become a successful retained proof;
background work and newer foreground turns keep their own activity state.

The lifecycle saves a validated proof before publishing its completed child
result. A later resume can finish that publication even after native retention
expires, then import the accepted assignment once using its existing evidence,
task, prompt and commit guards. A receipt alone cannot finish a running worker.
Use ordinary lifecycle drive/resume for that saved assignment. When proof was
already lost (including historical #78), inspect the original state and work;
neither transcript EOF nor receipt acceptance rebuilds the lost native facts.
Live `recover` still requires its existing live identity and explicit safeguards.

## Native program status

OSC 7501 reports take precedence for basic displayed status. JSON exposes raw records and applicable presentation in `program_status`; `agent` retains provider identity and correlated state. Keep hooks enabled for submission acknowledgement, conversation identity, guarded completion and unsupported agents. See [Program status](PROGRAM_STATUS.md) for precedence, lifetime, partial support and remote behavior.
