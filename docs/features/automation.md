# Automate a workspace

[All features](README.md) · [Agent control](agents.md) · [Plugins](plugins.md)

Use `yinz run` to start a program and `yinz action` to control its pane.

## Choose the session and target

Inside Yinz, run `yinz action context` to see the host, session, calling
pane, project and background services. Right after a split, the agent
service may need a moment to catch up.

To act on the calling terminal, keep the full **`YINZ_PANE_REF`** across
helpers and retries. Focus can change while a script runs. Actions such
as `close-pane --pane-ref "$YINZ_PANE_REF"` check the reference at execution.

Use `yinz action run-macro NAME` to run [a macro](configuration.md#create-your-own-palette-actions)
and `yinz action open-sessions` for the interactive picker. In scripts,
list sessions and replace `work` with the session you want to control.

```sh
yinz list-sessions --short
yinz --session work action list-tabs --json
yinz --session work action list-tab-groups --json
yinz --session work action list-panes --all --json
```

- Build `--pane-id` from `id` and `is_plugin`. ID 7 is `terminal_7` if
  `is_plugin` is false and `plugin_7` if true. A bare number means a terminal.
- Use stable tab and group IDs. Display positions change as tabs move.
  Look up new IDs after [moving work between sessions](sessions.md#move-running-work).
- Use [`--remote HOST`](remote.md) to control a remote session or
  `action new-pane --remote-host HOST` to run one program elsewhere.

## Run a job and collect its output

Run this in Bash or Zsh inside Yinz. It saves the pane ID printed by `run`,
keeps focus in your pane and prints the job's output after it exits.

```sh
(
    set -e
    pane=$(yinz run --no-focus -- sh -c 'pwd && ls -1')
    yinz action pane-wait "$pane" --exited
    yinz action dump-screen --pane-id "$pane" --full
)
```

**`--exited` confirms the program exited.** Check `exit_status` in the wait
result for success. Leave the pane open for `dump-screen`. If you only need
the exit status, use a [blocking wait](../CLI_CAPABILITIES.md#slow-and-blocking-actions).

```sh
yinz run --block-until-exit --close-on-exit -- git diff --check
```

Use `action new-pane` to launch a plugin or `action new-tab` to open
a [layout](workspace.md#save-and-reuse-layouts).

## Drive an interactive program

Wait for a prompt before sending input. Here `set -e` stops the script
if the program never displays `Ready`.

```sh
(
    set -e
    pane=$(yinz run --no-focus -- sh -c 'echo Ready; read line; echo "got $line"')
    yinz action pane-wait "$pane" --contains 'Ready'
    yinz action paste --pane-id "$pane" 'status'
    yinz action send-keys --pane-id "$pane" Enter
    yinz action pane-wait "$pane" --contains 'got status'
)
```

- `--contains` matches literal text on the current screen, even if already
  present. Use `--closed` to wait for the pane to disappear. `pane-wait`
  defaults to 30 seconds. Override it with `--timeout SECONDS`.
- `paste` uses bracketed paste. `write-chars` sends text, `write` sends bytes
  and `send-keys` sends keys such as `"Ctrl a"` or `"Alt Shift b"`.
- **Queued input can arrive after a confirmation timeout.** Inspect the pane
  before retrying. For a coding agent, [track the submission](../AGENT_CLI.md#outcomes-and-deadlines)
  through dialogs and timeouts.

## Read a snapshot or follow a stream

**Read once.** Add `--full` for scrollback and the latest output even
when scrolled up, `--ansi` for styling or `--path` to write a file.

```sh
yinz --session work action dump-screen --pane-id terminal_7
```

**Follow a pane.** Each `pane_update` contains a viewport snapshot.
This example also requests 50 lines of scrollback on the initial update.
JSON reports [pane closure](../CLI_CAPABILITIES.md#closed-panes).
Omit `--format json` for plain text snapshots.

```sh
yinz --session work subscribe --pane-id terminal_7 --scrollback 50 --format json
```

**Track session changes.** Each JSON line has `event` and `payload` fields.
Omit `--type` for all streamable plugin events. For agent lifecycle events
with a resume cursor, use [`agent watch`](../AGENT_CLI.md#subscribe-to-agent-lifecycle-events).

```sh
yinz --session work events --type PaneUpdate --type TabUpdate
```

To keep records across sessions, use [project and agent commands](agents.md)
or [shared plugin data](plugins.md#build-a-plugin-and-share-data-across-sessions).
