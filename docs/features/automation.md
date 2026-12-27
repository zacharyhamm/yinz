# Automate a workspace

[All features](README.md) · [Agent control](agents.md) · [Plugins](plugins.md)

Use `yinz run` to start a program and `yinz action` to control its pane.
You can wait for a prompt, send input and collect the result.

## Choose the session and target

Inside Yinz, run `yinz action context` to see the host, session, calling
pane, project and background services. Right after a split, the agent
service may need a moment to catch up.

Yinz identifies the calling terminal by its inherited **`YINZ_PANE_REF`**.
Pass that full reference to helpers and keep it across retries. Focus
can change while a script runs. Commands that accept `--pane-ref`, such as
`action close-pane`, check the reference when they act.

Outside Yinz, list sessions first. Replace `work` with the one you want
to control.

```sh
yinz list-sessions --short
yinz --session work action list-tabs --json
yinz --session work action list-tab-groups --json
yinz --session work action list-panes --all --json
```

- For `--pane-id`, use `id` and `is_plugin` from `list-panes`. ID 7 is
  `terminal_7` if `is_plugin` is false and `plugin_7` if true. A bare
  number means a terminal. IDs belong to one session.
- Use stable tab and group IDs. Display positions change as tabs move.
  Look up new IDs after [moving work between sessions](sessions.md#move-running-work).
- Use [`--remote HOST`](remote.md) to control a remote session or
  `action new-pane --remote-host HOST` to run one program elsewhere.

## Run a job and collect its output

Run this in Bash or Zsh inside Yinz. It opens a pane without taking
focus, lists the directory, waits up to 30 seconds and prints the output.

```sh
(
    set -e
    pane=$(yinz run --name Inventory --no-focus -- sh -c 'pwd && ls -1')
    yinz action pane-wait "$pane" --exited --timeout 30
    yinz action dump-screen --pane-id "$pane" --full
)
```

`run` prints the new pane ID. The script saves it in `pane` for both
actions. **A successful wait means the program exited.** Check
`exit_status` in the JSON for the job's result. The pane stays open
so you can inspect the output or press `Enter` to run the job again.

To get the program's exit status directly and close the pane on exit,
try this in a Git checkout.

```sh
yinz run --block-until-exit --close-on-exit -- git diff --check
```

`--block-until-exit` returns on command exit or pane closure. `--blocking`
waits for the pane to close too. If no exit status is available, for
example after a signal, Yinz returns 2. See
[blocking actions](../CLI_CAPABILITIES.md#slow-and-blocking-actions)
for success and failure conditions.

### Choose how the job appears

| Goal | Command or option |
| --- | --- |
| Keep typing while a command opens | `yinz run --no-focus` or `yinz action new-pane --no-focus` |
| Choose placement | `--tab-id`, `--direction right`, `--stacked` or `--floating` |
| Return to the original pane after a tool exits | `yinz run --in-place --close-on-exit -- PROGRAM` |
| Wait for `Enter` before starting | `yinz run --start-suspended -- PROGRAM` |
| Jump to a file in your editor | `yinz edit --floating --line-number 12 README.md` |
| Create or reuse a named tab | `yinz action go-to-tab-name logs --create` |

`action new-pane` can also launch a plugin. `action new-tab` accepts
[layouts](workspace.md#save-and-reuse-layouts) and prints the new tab IDs
unless you request a blocking wait.

## Drive an interactive program

This program prints `Ready`, reads one line and echoes it back. The script
waits for both the prompt and the reply. If the first wait fails, `set -e`
stops the script before it sends input.

```sh
(
    set -e
    pane=$(yinz run --no-focus -- sh -c 'echo Ready; read line; echo "got $line"')
    yinz action pane-wait "$pane" --contains 'Ready' --timeout 30
    yinz action paste --pane-id "$pane" 'status'
    yinz action send-keys --pane-id "$pane" Enter
    yinz action pane-wait "$pane" --contains 'got status' --timeout 30
)
```

- `--contains` matches literal text on the current screen, even if it was
  already there. Choose text specific to each step. Use `--closed` to wait
  for the pane to disappear.
- `paste` uses bracketed paste. `write-chars` sends text, `write` sends bytes
  and `send-keys` sends keys such as `"Ctrl a"` or `"Alt Shift b"`.
- **An unconfirmed action can still take effect.** If Yinz reports a
  confirmation timeout and exits with status 2, inspect the pane before
  retrying. Queued input can arrive later and submit twice.

For a coding agent, use [conversation and submission IDs](agents.md#coordinate-workers-from-a-shell)
to track a specific prompt across dialogs or timeouts.

## Read a snapshot or follow a stream

Replace `work` and `terminal_7` with a running session and one of its panes.
Run each command separately.

**Read the screen once.** Add `--full` for scrollback and the latest
output even if someone scrolled up, `--ansi` for styling or `--path` to
write a file.

```sh
yinz --session work action dump-screen --pane-id terminal_7
```

**Follow pane output.** This starts with the last 50 lines of scrollback,
then streams updates as JSON. Omit `--format json` for raw text. Hiding
the pane keeps the subscription. Closing it sends a pane-closed message.

```sh
yinz --session work subscribe --pane-id terminal_7 --scrollback 50 --format json
```

**Track session changes.** Each JSON line has `event` and `payload` fields.
Omit the filters for all streamable events, or select changes such as
`CommandPaneExited` and `CwdChanged`.

```sh
yinz --session work events --type PaneUpdate --type TabUpdate
```

For agent events with a resume cursor, see
[`agent watch`](../AGENT_CLI.md#subscribe-to-agent-lifecycle-events).
To keep records across sessions, use [project and agent commands](agents.md)
or [shared plugin data](plugins.md#build-a-plugin-and-share-data-across-sessions).
See the [CLI reference](../CLI_CAPABILITIES.md) for timeouts and return values.
