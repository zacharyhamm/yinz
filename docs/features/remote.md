# Remote sessions and panes

[All features](README.md) · [Sessions](sessions.md) · [Native windows](terminal.md)

Use **`--remote`** for a whole session on another machine. Use
**`--remote-host`** to run just one pane there. In these examples,
`build-box` is an SSH host or alias and `work` is a session on it.

| Goal | Command |
| --- | --- |
| Attach in this terminal | `yinz attach --remote build-box work` |
| Attach in a local native window | `yinz terminal --remote build-box work` |
| List agents without attaching | `yinz --remote build-box --session work agent list --json` |
| Add a remote shell to the current session | `yinz action new-pane --remote-host build-box` |

## Prepare the connection

[Install matching Yinz versions](../../README.md#install) on both machines.
Either can run Linux or macOS. Replace `build-box` with your SSH alias or
a destination like `dev@example.org`. Verify the host key on first connection.

```sh
yinz --version
ssh build-box yinz --version
ssh -o BatchMode=yes build-box yinz --version
```

All three commands should print the same version. The last checks that
SSH can run Yinz without prompting. If it fails, check your SSH keys or
agent and the remote shell's `PATH`. The SSH server must allow Unix socket
forwarding. Set ports, identities and jump hosts in `~/.ssh/config`.
See the [SSH setup example](../REMOTE_SESSIONS.md#setup).

## Find, create and switch sessions

Run `yinz list-sessions --remote build-box --short` to see session names.

| To connect from your terminal | Command |
| --- | --- |
| Join the only live session or choose from a list | `yinz attach --remote build-box` |
| Join, restore or create `work` | `yinz attach --remote build-box work --create` |
| Start a new session with an unused name | `yinz --remote build-box --session experiment` |

Omit `--create` to require a live session named `work`. Restored commands
wait for `Enter`. With no name and no live session, `yinz attach --remote build-box`
asks before creating one. `yinz terminal --remote build-box` creates one
automatically in a native window.

Yinz remembers the host once you see the first screen. The pickers in
`yinz attach` and `yinz terminal` then include its sessions.

- **Switch session…** lets you move between machines. A failed switch
  leaves the current session open.
- **New remote session…** creates a session on a remembered host.
- **Find tab…**, **Find pane…** and `yinz action switch-session NAME`
  search only the current host.

Native [bookmarks](sessions.md#bookmark-a-session-in-a-native-window)
identify sessions by host and name. Removing a bookmark leaves the session
running and the host in the picker. See
[how to forget a host](../REMOTE_SESSIONS.md#native-window).

## Run commands across machines

### Target a remote session

From your local shell, name the remote host and session. You can omit
`--session` if exactly one session is running there.

```sh
yinz --remote build-box --session work action list-panes --json
yinz --remote build-box --session work run --cwd /srv/app -- make test
yinz --remote build-box --session work events
```

The last command streams events until you stop it or the session ends.
You can also [watch panes](automation.md#read-a-snapshot-or-follow-a-stream),
send prompts and manage plugins. **If the connection drops, check the
result before retrying.** Yinz doesn't replay the command.

Working directories and edited files live on the session host, so
`/srv/app` must exist on `build-box`. The CLI reads prompt files, JSON
requests and layouts locally. For `agent spawn`, give an absolute `--cwd`
or name a project registered on the remote host with `--project`.
See [remote path rules](../REMOTE_SESSIONS.md#cli-commands).

### Run one pane on another host

From inside a session, open a remote shell or run a single command.

```sh
yinz action new-pane --remote-host build-box
yinz action new-pane --remote-host build-box --cwd /srv/app -- make test
```

You can combine the flags. This command asks the `work` session on
`build-box` to run tests on `test-box`.

```sh
yinz --remote build-box --session work action new-pane \
  --remote-host test-box --cwd /srv/app -- make test
```

Here `build-box` needs SSH access to `test-box`. Install Yinz and check out
the project on `test-box` first. Yinz doesn't copy project files.

### Launch a remote agent

Install the provider and its [hooks](agents.md#start-a-conversation) on
the pane's host. Verify the checkout there first. Yinz can't check the
remote worktree, so you must supply an existing absolute directory and
`--allow-outside-worktree`.

```sh
yinz agent spawn --kind codex --remote-host build-box \
  --cwd /srv/app --allow-outside-worktree --json
```

Omit project, branch, worktree creation and Bubblewrap options for this launch.

## Keep working through an outage

Detaching leaves the session running. After the first screen appears,
interactive clients retry a lost connection using the session's last
known name. Reconnecting requires a live session even with `--create`.
Authentication and version errors [stop retries](../REMOTE_SESSIONS.md#errors).

**Wait for the connection to return before typing.** What happens to
keystrokes depends on the message you see.

| Status | What happens |
| --- | --- |
| Terminal reconnecting | Yinz keeps the last screen visible and discards input. `Ctrl+c` cancels locally. |
| Native window reconnecting | Yinz discards input until the window redraws. After one second, `Ctrl+Shift+R` skips a retry delay and `Ctrl+Shift+Q` stops recovery. |
| **No contact** over QUIC | Queued input reaches the host if the same tunnel resumes. A new connection loses unsent input. |
| One pane connecting for the first time | Yinz queues input for that pane. Other panes remain usable. |
| One pane disconnected | Yinz discards new input and tries to recover the existing process without rerunning its command. |

A remote pane retries for up to 30 minutes. Press `Enter` to retry once
it stops. The host ends a process after 30 minutes without a session
holding it. If you closed a disconnected pane, reclaim the process
**before that deadline**.

In the destination session, list survivors and replace `TOKEN` with the
full token from the list.

```sh
yinz pty-host list --host build-box
yinz pty-host adopt --host build-box TOKEN
```

While a pane is disconnected, you can't move it to another session
or update its session. Reconnect or close the pane first. See
[remote pane recovery](../REMOTE_SESSIONS.md#remote-panes-after-a-lost-connection).

## Use QUIC in a native window

SSH forwarding is the default. A native window can use QUIC to keep its
connection through short outages and address changes. Edit `config.kdl`
**on the machine displaying the window**, then open a new window.

```kdl
terminal {
    remote_transport "quic"
    quic_keep_alive_ms 5000
}
```

SSH still starts the connection. QUIC needs a direct UDP route to the
host on a free port from 60000 to 61000. If UDP can't connect within
three seconds, the window falls back to SSH. A certificate mismatch
stops the connection. Keep SSH for hosts reachable only through a jump
host. Terminal clients and remote panes always use SSH.

The tunnel can resume after up to ten minutes without contact, including
time asleep. A stalled write can trigger reconnection sooner. A shorter
keep-alive interval detects outages sooner but uses more idle traffic.
The default is 5000 milliseconds. The range is 500 to 30000.
See [QUIC setup and fallback](../REMOTE_SESSIONS.md#quic-tunnel).

## Show keystrokes sooner

For faster typing feedback over SSH or QUIC, set `predictive_echo true`
in the local `terminal` block and open a new window. The window displays
some keystrokes before the host confirms them. Wait for a password prompt
before typing a password. Hover over the globe beside the host name to
check the transport and prediction status.
See [predictive echo](../native-terminal.md#predictive-echo) for its limits.
