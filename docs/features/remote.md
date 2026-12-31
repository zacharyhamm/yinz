# Remote sessions and panes

[All features](README.md) · [Sessions](sessions.md) · [Native windows](terminal.md)

Use `--remote` to choose the **session host**. Use `--remote-host` to run
**one pane** elsewhere. Here `build-box` is an SSH alias or `user@host`.

## Prepare the connection

[Install the same Yinz version](../../README.md#install) on both machines.
Verify the host key and check that all three commands print the same version.

```sh
yinz --version
ssh build-box yinz --version
ssh -o BatchMode=yes build-box yinz --version
```

The last command tests access without prompts. If it fails, check your
keys, SSH agent and remote `PATH`. See [SSH setup](../REMOTE_SESSIONS.md#setup)
for forwarding, ports and jump hosts.

## Find, create and switch sessions

| Goal | Command |
| --- | --- |
| List sessions | `yinz list-sessions --remote build-box --short` |
| Choose a session | `yinz attach --remote build-box` |
| Join a running session | `yinz attach --remote build-box work` |
| Join, restore or create | `yinz attach --remote build-box work --create` |
| Open a local native window | `yinz terminal --remote build-box work` |
| Require an unused name | `yinz --remote build-box --session experiment` |

With no name, both interactive clients join the only running session or
offer a choice. If none are running, `attach` asks before creating one
and `terminal` creates one automatically. With a name, add `--create` to
allow restoration or creation. Press Enter to start a restored command.

After the first screen, Yinz remembers the host for future pickers.
Choose **Switch session…** to change machines or **New remote session…**
to start a session on a remembered host. Removing a
[bookmark](sessions.md#bookmark-a-session-in-a-native-window) leaves the
host in the picker. See [how to forget a host](../REMOTE_SESSIONS.md#native-window).

## Run commands across machines

### Target a remote session

From your local shell, pass `--session` unless exactly one session is
running on the host. The working directory must exist there.

```sh
yinz --remote build-box --session work action list-panes --json
yinz --remote build-box --session work agent list --json
yinz --remote build-box --session work run --cwd /srv/app -- make test
yinz --remote build-box --session work events
```

The last command streams events until stopped. If a connection drops,
check the result before retrying. Yinz never replays a command. See
[remote path rules](../REMOTE_SESSIONS.md#cli-commands).

### Run one pane on another host

From a running session, open a shell or run a command on `build-box`.

```sh
yinz action new-pane --remote-host build-box
yinz action new-pane --remote-host build-box --cwd /srv/app -- make test
```

You can combine the flags. Here the session on `build-box` needs SSH
access to `test-box`, where Yinz and the project must already exist.

```sh
yinz --remote build-box --session work action new-pane \
  --remote-host test-box --cwd /srv/app -- make test
```

### Launch a remote agent

Install the provider and its [hooks](agents.md#set-up-activity-reports)
on the pane's host. Verify the checkout yourself. Yinz requires an
existing absolute directory and `--allow-outside-worktree`. Omit project,
branch, worktree creation and Bubblewrap options.

```sh
yinz agent spawn --kind codex --remote-host build-box \
  --cwd /srv/app --allow-outside-worktree --json
```

## Keep working through an outage

**Wait for the connection to return before typing.** During reconnection
Yinz discards input. A QUIC **No contact** warning means the original
tunnel may still deliver queued input. Check the line before retrying.

- In a terminal, Ctrl+C stops recovery. In a native window, after one
  second Ctrl+Shift+R skips a delay and Ctrl+Shift+Q stops recovery.
- A new remote pane queues input until its first connection. A disconnected
  pane retries the existing process for 30 minutes. Press Enter to retry
  again. Reconnect or close the pane before a move or session update.
- If you closed a disconnected pane, [reclaim the process](../REMOTE_SESSIONS.md#remote-panes-after-a-lost-connection)
  before it spends 30 minutes without an owner.

See [connection errors](../REMOTE_SESSIONS.md#errors) if retries stop.

## Use QUIC in a native window

For a connection that can survive address changes and short outages,
set `remote_transport "quic"` in the local `terminal` block and reopen
the window. SSH still starts the connection. QUIC needs a direct route
to UDP ports 60000–61000. Keep SSH for jump-only hosts. See
[QUIC configuration and fallback](../REMOTE_SESSIONS.md#quic-tunnel).

Hover over 🌐 beside the host in the tab or compact bar to see whether
the window is using QUIC or SSH. On QUIC, the [connection details](../REMOTE_SESSIONS.md#the-ssh-mark)
also show round-trip latency and outgoing packet loss as they change.
For live readings, open an interactive window without `--record` or
`--duration-secs`.

## Show keystrokes sooner

Set `predictive_echo true` in the same block for faster feedback over
SSH or QUIC. Wait for the password prompt before typing a password.
Hover over 🌐 to check whether echo prediction is on.
See [predictive echo](../native-terminal.md#predictive-echo) for limits.
