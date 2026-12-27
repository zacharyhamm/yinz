# Remote sessions over SSH

Start with the [remote session guide](features/remote.md) to connect over
SSH. Once Yinz is [installed on both machines](#setup), you can also
[run commands from your local shell](#cli-commands) without attaching.

The native library accepts an already-established SSH-forwarded IPC stream, or
prepares a session and its forward itself with the same SSH options, environment and
compatibility checks as the terminal client, owning that forward for one attachment.
It negotiates portable media, inline or in ACK-paced chunks, and never relies on a
path on the remote host. It uses the remote server's session settings.
See [native attachment and recovery](native-terminal.md#structured-rendering-protocol)
for the wire contract.

## Native window

`yinz terminal --remote HOST` opens a native window on your machine attached to a session
on an SSH host. HOST is an `ssh_config` alias or `user@host`:

```sh
yinz terminal --remote build-box work            # attach to the session named work
yinz terminal --remote build-box work --create   # create work if it does not exist
yinz terminal --remote user@host                 # choose, attach or create on this host
```

`--remote` works before or after `terminal`. Without a name, the window attaches to
the only running session or opens a picker when there are several. If the host
reports no sessions, Yinz creates one with a name chosen by the remote host.
Discovery errors and unavailable sessions do not trigger creation. A missing
named session still needs `--create`. Headless and duration-limited launches
report ambiguous choices and exit.

Bare `yinz terminal` includes remembered hosts in its [session picker](native-terminal.md).
It only lists their sessions until you select one.

Yinz remembers HOST once a native window shows the session's first frame, or once
`yinz attach --remote HOST` renders. A connection that fails before that adds nothing, and
neither do runs with `--headless` or `--duration-secs`. If the host cannot be saved, the error
goes to the client log and the window carries on.

In the command palette of a terminal client or native window, choose
**New remote session…** and select a remembered SSH host. You can also
search for a host in **Switch session…** and press Enter on its **no live
sessions** row. Give the session a name or leave the field blank for the
host to choose, then select **Create and switch**. As with `yinz --remote HOST`,
the host refuses a name that belongs to a running or saved session.
Cancelling the switch keeps you attached to the original session. If the
host already created the new session, you can find it in **Switch session…**.

With any host remembered, bare `yinz attach` on a terminal also opens a picker and queries the
remembered hosts over SSH, instead of attaching directly to the only local session.

To undo this, remove the host from `remote-hosts.json` in Yinz's cache directory. The file is a
JSON list of strings, one for each host. Remove one entry, or the whole file to forget every host.
Keep the file valid JSON, for example without a comma after the last entry, because otherwise Yinz
lists no remembered host and saves none until the file is corrected or deleted.
The directory is usually `~/.cache/yinz` on Linux and
`~/Library/Caches/org.Yinz-Contributors.Yinz` on macOS, and `yinz setup --check` prints it as
`CACHE DIR`. Attaching to the host again adds it again.

- **Authentication.** SSH runs without prompts (`BatchMode=yes`), so the host needs key or
  agent authentication. Accept a new host key once with `ssh HOST` in a terminal; a host-key
  failure says so.
- **Connecting.** The window opens at once with "Connecting to HOST" while SSH discovers,
  bootstraps and forwards the session off the window's event loop. Esc or closing the window
  cancels it and exits 130. SIGINT, SIGTERM, SIGHUP and SIGQUIT cancel it, or end an
  established attachment, with status 128+N.
- **Startup errors.** If authentication, host-key verification, bootstrap or compatibility
  checks fail, the diagnostic and suggested action go to stderr and the client log. A desktop
  launch also shows the error in the window until Esc or close. The command exits 1. Terminal
  launches and runs with `--headless` or `--duration-secs` exit immediately on a startup error.
  Discovery and named-session failures carry the same SSH diagnostics as `yinz attach --remote`.
- **Local overrides.** `--working-directory`, `--session`, `--data-dir`, `--server`, layouts
  and other local session options are refused before any SSH. Configure the session on the
  remote host.
- **Forward lifetime.** Each attachment owns its SSH process and local forwarding socket.
  Losing the connection releases both before the first retry. Detaching, session exit,
  closing the window, a startup failure or a signal also releases them. A signal also releases
  a connection the window is opening in the background. Closing the forward leaves the remote
  session running.
- **Session loss.** If the active session disconnects, the window switches to another
  [live bookmark](native-terminal.md#session-bookmarks-and-switching) if one remains.
  Temporary loss of QUIC contact leaves the session active.
- **Reconnecting.** After its first frame, a graphical window without a duration limit
  reconnects if no other session remains connected. It keeps the last screen visible
  and marks it stale if the forward closes, a socket write fails or stalls
  for 3 seconds, or the machine wakes from sleep. Over a QUIC tunnel, an
  [outage](#when-the-tunnel-goes-silent) and a [sleep](#when-the-machine-sleeps) are treated
  differently. The overlay shows the host, session,
  attempt number and time until the next retry or the current attempt's deadline. The first
  retry starts immediately. Further retries wait 1, 2, 4, 8, 16, then 30 seconds, with ±20% jitter and a maximum wait of
  30 seconds. Once the overlay has been visible for a second, press Ctrl+Shift+R to skip
  a pending retry delay. An attempt already in progress keeps running. Each attempt has
  30 seconds to finish. After a minute of healthy attachment, the next loss starts the
  sequence again. Retries attach to the same session by its latest
  known name, following renames. If a write fails because the remote session is ending the
  attachment, the window reads on for up to a second and ends with the session's reason
  instead of reconnecting. Even with `--create`, retries require a running session. Input
  while reconnecting, including Esc and Ctrl-C, is discarded and never resent. Input resumes
  after the replacement negotiates native rendering and the window displays its first
  complete repaint, so images, size and colors match the window. A switch to another session that
  was still opening is dropped with the connection. The window says so after it has reconnected, or
  in the message that it stops with. If recovery discarded input
  from a held key, release it and press it again after the repaint. Each replacement releases
  the forward it replaces. Hiding, minimizing
  or throttling a window is not mistaken for a loss, and a hidden window whose forward drops still
  reconnects. Retries reuse the host argument, environment, [`remote_transport`](native-terminal.md#remote-transport)
  and `quic_keep_alive_ms` captured locally at launch or when the window switched hosts.
  Recovery always follows the host of the session on screen, and does not run once the
  window has switched to a session on this machine. With `remote_transport "quic"`, each retry prepares a new
  [tunnel](#quic-tunnel). A tunnel that loses contact is given up to 10 minutes to resume, and
  until then the window [shows a notice](#when-the-tunnel-goes-silent) instead of this overlay. Each new SSH process reads the current OpenSSH configuration, so changes to a host alias or
  its identity file setting can affect the next attempt.
- **Stopping.** Ctrl+Shift+Q, once the overlay has been up for a second, or closing the
  window stops reconnecting and exits 130. A signal exits 128+N. Authentication, host-key,
  missing-Yinz, missing-session, compatibility and forwarding-permission failures stop
  retries and exit 1. A server-reported attachment error or a definitive native protocol
  error also ends the attachment with status 1. The diagnostic goes to the client log and
  stderr. An unbounded desktop launch shows the diagnostic, the log path and a command to reattach after correcting
  the problem. The command includes the launch’s `--config` and `--config-dir` selections.
  Use the Up and Down arrow keys to scroll, or End to jump to the command and log path.
  Press Esc or close the window to exit. Staged IPC writes can delay control handling until
  their write timeout. The replacement frame is prepared before the window presents it.
- **Other exits.** Detaching or normal session exit closes the window with status 0.
  An explicit disconnect from the server ends the attachment. Failures before the first
  frame end startup. Captures with `--headless` or `--duration-secs` and library attachments through
  `run_forwarded` or `run_prepared` end when the connection drops.
- **Switching.** A plain named `SwitchSession` keybinding or
  `yinz action switch-session` stays on the same host. A usable live bookmark
  resumes immediately on its own forward with its own SSH environment and
  transport, even on the same alias. There is no first-frame wait or Esc
  cancellation period. A missing or stale connection or a specific tab or
  pane target opens a fresh connection with the current connection's settings.
  The host creates or restores the named session if necessary, so a mistyped
  name can start a new session. Until the first frame arrives, your input
  goes to the current session. Esc cancels the opening unless the tunnel
  contact notice is showing. The new session may already be running.
  A failed opening leaves the current session visible. Unnamed requests
  and layout or directory overrides are refused. There is no local fallback.
  Numbered shortcuts attach only to running sessions. To
  move the window to another machine, choose a session from
  [**Switch session**](native-terminal.md) in the command palette. It lists the running sessions of
  this machine and of every remembered host. A new host must first be remembered: open a window
  there with `yinz terminal --remote HOST`.

[**Manage session bookmarks…**](native-terminal.md#session-bookmarks-and-switching)
also shows shortcuts for offline hosts. To check for deleted sessions the window
asks only remembered or connected hosts, batching names for each host in a
read-only `yinz remote-sessions --check-names` request. This checks saved
layouts as well as running sessions. The normal session list cannot confirm a
deletion. If a host rejects the option or sends an incomplete reply, the
manager shows **Could not verify** and keeps the bookmarks. You can still
move or remove them manually. Even if the host cache is cleared, pressing a
bookmark’s number with **Ctrl+Shift** still tries to attach to the running
session on its saved SSH alias.

Run the terminal client on your machine and keep the session server on an SSH host:

```sh
yinz attach --remote user@host
yinz attach --remote user@host work
yinz attach --remote build-box work --create
yinz --remote user@host
yinz --remote user@host --session work
```

Without a session name, Yinz discovers sessions on the specified host. It attaches to the only running session, or opens a picker on a terminal when there are several. The picker only shows sessions from that host. If no sessions are active, Yinz asks on a terminal whether to create a new session, which the remote host names; noninteractive callers get an error instead. Noninteractive callers must supply a name when discovery returns several sessions.

`yinz --remote HOST` always starts a new session on the host and attaches to it. The remote host names the session unless `--session` names it. It refuses a name that is already taken on the host, whether the session is running or can be resurrected. Without a subcommand it rejects the same local overrides as remote attach.

`--create` requires a session name. It attaches to an existing session, restores an exited session, or creates a new session. It refuses to replace an unresponsive server. Restored commands retain the normal suspended state.

## CLI commands

`--remote HOST` works before or after subcommands. Select a running session with
`--session NAME`; otherwise commands use the only running session on that host.
Zero or multiple sessions produce an error. A local shell's session and pane
identity never select a remote target.

```sh
yinz --remote build-box --session work action list-panes --json
yinz --session work events --remote build-box
yinz --remote build-box --session work agent list --json
yinz --remote build-box --session work data catalog
yinz --remote build-box --session work run --cwd /srv/project -- make test
yinz list-sessions --remote build-box --short
yinz kill-session --remote build-box work
```

Actions, pane run/edit/plugin/pipe commands, agent control and archives, data,
render subscriptions, event streams, and read-only watchers use the remote
session. Plugin lifecycle commands and logs, pane adoption, session listing,
and session kill/delete commands also support `--remote`. All-session lifecycle
commands apply to the selected SSH host and ask for confirmation on the local
terminal unless `--yes` is given.

Input files (request JSON, agent prompts, config fragments, and layout source)
and stdin are read locally, and a layout name resolves through the local
`layout_dir`. `switch-session --layout` sends the layout's text, without a
sibling swap layout file. Paths used by the session, including working
directories, edited files, and plugin locations, refer to the remote machine.
An omitted working directory uses the remote session's defaults, except that
`agent spawn` requires an absolute `--cwd` or `--project`. Plugin locations inside a layout
file are the exception to remote paths: the layout is parsed locally, so `~` and
relative `file:` locations resolve here. `--remote-host` and `pty-host --host`
still select a pane's machine independently of the machine hosting the session.

Local setup, skills, hook installation, plugin authoring/repository commands,
standalone agent launchers, and supervisor administration without a live-session
target reject `--remote`. Ordinary session commands never create a missing
session or replay a request after a connection failure.

## Setup

Install compatible Yinz versions, including the builtin plugins, on both machines. The Yinz version, client/server contract version, and remote bootstrap version must match. The remote installation must be available on the SSH command's `PATH`.

The remote bootstrap version covers the `yinz remote-session`, `yinz remote-sessions`, `yinz remote-command`, and `yinz remote-relay` commands that SSH runs, and their JSON replies. It changes independently of the client/server contract, which stays the same across additive IPC changes. A remote that predates bootstrap versioning rejects the `--bootstrap-version` flag before it starts anything. Yinz reports that rejection as a compatibility mismatch rather than a command-line error.

Use OpenSSH on both machines. The SSH server must allow Unix-socket forwarding (`AllowStreamLocalForwarding yes`). macOS and Linux can serve either role. Windows is not supported.

Configure key or agent authentication and verify the host key before attaching:

```sh
ssh build-box yinz --version
```

Yinz uses `BatchMode=yes`, so it cannot ask for passwords or key passphrases. Load encrypted keys into your SSH agent first. Host-key verification follows your SSH configuration.

Use `~/.ssh/config` for host aliases, ports, identity files, and jump hosts:

```sshconfig
Host build-box
    HostName build.example.com
    User developer
    Port 2222
    IdentityFile ~/.ssh/id_ed25519
    ProxyJump gateway.example.com
```

The client owns a separate foreground SSH connection. Connection multiplexing is disabled for that connection. See the [OpenSSH configuration reference](https://man.openbsd.org/ssh_config.5).

### Compression

Yinz asks OpenSSH to compress the connection a session attaches through, with
`-o Compression=yes`. This covers native windows and `yinz attach --remote`,
including the session picker and recovery. The short bootstrap commands and remote
panes are not compressed by Yinz. Terminal frames shrink enough that a slow link shows
a prompt promptly after a Ctrl-C; see
[the measurements](native-terminal.md#pacing-budgets-and-cleanup).

- The option takes precedence over `Compression no` in your SSH configuration. There
  is no Yinz setting to turn it off.
- If the SSH server refuses compression (`Compression no` in `sshd_config`), the
  session connects without it. On a slow link, a large window can then take several
  seconds to show new output after a flood.
- Compressing images that do not shrink, such as photographs, costs CPU time. OpenSSH's
  zlib level compresses about 36-40 MB/s of such pixels, estimated with Python's zlib
  rather than through SSH. That is slower than sending them only on links above roughly
  300 Mbit/s, where a 100 MiB image takes about 3 s longer.

### QUIC tunnel

With [`remote_transport "quic"`](native-terminal.md#remote-transport), a native remote window
attaches through a QUIC tunnel instead of `ssh -L`. The tunnel resumes after an outage of up to 10
minutes or a change of the client's address, and until then the window
[shows how long it has had no contact](#when-the-tunnel-goes-silent). It also
[outlasts a short sleep](#when-the-machine-sleeps) of the window's machine. Only native windows use the tunnel: `yinz attach --remote` and remote
panes stay on SSH.

```kdl
terminal {
    remote_transport "quic"
    quic_keep_alive_ms 5000
}
```

Set these on the machine displaying the window. Yinz captures them when you launch the
window or pick a host and reuses them on reconnect and update restart.

**Idle traffic and recovery.** `quic_keep_alive_ms` sets the idle ping interval for both
ends. It accepts a plain integer from 500 to 30000 milliseconds and defaults to **5000**.
A longer interval saves data but delays detection of a silent path. Recovery can take
several ping intervals, especially when the host has output waiting and needs to learn
your new address. For the previous fast recovery, set `quic_keep_alive_ms 500`.

One Linux loopback test with simulated 10 and 100 ms round trips and no random loss
measured the following. Idle figures are UDP payloads **per direction** over 20 seconds.
Recovery times start when the path returns after a simulated five-minute cut.

| Interval | Idle datagrams | Idle bytes | First queued bytes, either way | Host writes first after address change |
|---|---|---|---|---|
| 500 ms | 35–38 | 1143–1251 | 0.19–0.56 s | 0.28–0.56 s |
| 5000 ms | 4 | 134 | 1.18–9.34 s | 1.23–2.80 s |

These are sample times. Loss and the timing of the next probe can change them.
During SSH bootstrap the host advertises whether its relay accepts the interval.
If either end predates this setting but supports the tunnel, both use 500 ms.
A host without a relay still uses SSH forwarding.

SSH is still required. It authenticates you, bootstraps the session as for any other window, and
starts the tunnel's remote end with the hidden command `yinz remote-relay`. The window then starts
the local end, the hidden command `yinz remote-tunnel`, which connects to the relay over UDP and
serves a private Unix socket. Each end has a one-time certificate, and accepts only the peer whose
fingerprint arrived over SSH. Once the session has answered through the tunnel, no SSH connection
is left.

- **Address.** The window connects to the address behind the `HostName` that `ssh -G HOST`
  reports, so aliases work. It has to reach that address directly: `ProxyJump` and
  `ProxyCommand` do not carry UDP. See [Hosts behind ProxyJump](#hosts-behind-proxyjump).
- **Bind address.** The relay listens only on the address where the SSH connection arrived
  (`SSH_CONNECTION`), so the port is not open on the host's other addresses. If that address is
  not one of the host's own, the relay listens on all addresses of the same family. If SSH
  reports no usable address, it listens on all addresses.
- **Ports.** The relay uses the first free UDP port from 60000 to 61000. A firewall in
  front of the remote host must allow that range. Mosh uses the same range, and the two
  can run side by side because busy ports are skipped.
- **Compression.** The tunnel does not compress. On a slow link, SSH can be faster.

**Falling back to SSH.** The window attaches to the same session through `ssh -L`, without
bootstrapping it again, in these cases only:

- `ssh -G` fails, or the host name has no address here;
- the host's Yinz has no `remote-relay` command;
- the host has no free port in the range;
- UDP does not connect within 3 seconds.

The client log then has one warning with the reason; see
[Which transport is active](#which-transport-is-active). Each reconnect tries the tunnel again.

**Errors.** Everything else ends the attempt without a fallback, and is retried or shown like a
failure of the SSH forward. In particular, a certificate that is not the expected one is
an error and stops retries, because something else may have answered in the relay's place. So are a
version mismatch, an authentication failure, and a session that does not answer through the tunnel.

**The relay's life.** `yinz remote-relay` checks compatibility, finds the session, starts a
detached relay process, and prints the relay's UDP port and certificate fingerprint as one JSON
line. It then holds the relay. The line `keep` on its input lets go of the relay, which outlives
the SSH connection, and the command exits with 0. If its input ends without that line, the client has given up,
and the command ends the relay. After 35 seconds without either, it exits and leaves the relay to
its own limits.

The relay accepts one client and connects each of its QUIC streams to the session's socket. It
exits when its client closes the connection, after 10 minutes without contact, or after 30 seconds
if no client connects. SIGTERM, SIGINT and SIGHUP also end it, and it then closes the connection, so
the window reconnects at once if the network works. It first gives the session up to 10 seconds to
read input that has already arrived. The session keeps running.

**If the relay does not hear the close.** The relay cannot tell that its client is gone when:

- the window's own `yinz remote-tunnel` process crashes or gets SIGKILL, although the window
  reconnects at once;
- you close the window during a network outage;
- the window starts reconnecting during an outage because a write to the tunnel stalled for 3 seconds.

The host then keeps the dead client attached for up to 10 minutes:

- `yinz update` of that session fails for every client, after waiting 30 seconds for the dead one. It
  works again once the relay has given up.
- The dead client can still count when the session chooses its size.

`yinz remote-relay` was added without a new bootstrap version, so a host whose bootstrap
version matches can predate it. Such a host answers `unrecognized subcommand`. For this
command that means only that the relay is missing. For the other remote commands the same answer
means a host without bootstrap versioning, which is a compatibility mismatch.

#### Which transport is active

The window does not show its transport. With `remote_transport "quic"`, each attach adds one of these
lines to the client log, `$TMPDIR/yinz-<UID>/yinz-log/yinz.log` on the window's machine (`/tmp` when
`TMPDIR` is unset):

```text
Attached to HOST through a QUIC tunnel to ADDRESS:PORT
Attaching to HOST through SSH forwarding instead of the QUIC tunnel: REASON
```

With `remote_transport "ssh"` there is neither line. But a missing line does not prove that a window uses
SSH. All your Yinz processes on the machine share this log. At 16 MiB it moves to `yinz.log.old.0` in the
same directory, which replaces the previous one. An older line can therefore be in that file, or gone.

For a window that has been open for a long time, check the processes instead. While a window uses the
tunnel, its machine has a process with the argument `remote-tunnel`, whose `--relay` argument shows the
host's address. The host has a detached process with `remote-relay`. On Linux:

```sh
pgrep -af remote-tunnel                          # on the window's machine
ssh HOST "pgrep -af 'remote-relay --detached'"   # on the host; may also list this command's own shell
```

For a machine that runs macOS, replace `-af` with `-fl`. This follows the macOS manual page and has not
been run on a Mac. The client log lines are the same on both systems.

#### Hosts behind ProxyJump

SSH reaches such a host through the jump host, but the window looks up the host's `HostName` on its own
machine and sends UDP straight to that address. What happens depends on the address:

- **The name is unknown here.** The window uses SSH at once and starts no relay.
- **The address does not answer.** The window uses SSH after the 3-second UDP limit. Every attach and
  every reconnect waits for that again.
- **The address belongs to another machine here**, as private addresses and `127.0.0.1` can. Usually
  nothing answers, and the window uses SSH after 3 seconds. If another Yinz relay answers on that
  port, its certificate is refused. That is an error, and the window does not use SSH.

Use `remote_transport "ssh"` for these hosts, unless their address is also reachable directly. The
setting applies to every native remote window and has no per-host form. To keep `"quic"` for other
hosts, put `remote_transport "ssh"` in a separate file and name it when you open the window:

```sh
yinz --config FILE terminal --remote HOST
```

- FILE replaces `config.kdl`, so repeat any other settings that the window needs.
- Drop-ins in `config.d` still apply on top of FILE. If one of them, including
  `config.d/yinz-managed.kdl`, sets `remote_transport`, FILE's value has no effect. Move the setting from
  the drop-in to `config.kdl`, or use a separate configuration directory with its own `config.kdl`:
  `yinz --config-dir DIR terminal --remote HOST`.

#### When the tunnel goes silent

If the network goes away, or the relay or its host stops without closing the connection, the window
keeps its last screen and stays attached for up to 10 minutes. The helper reports silence
after one keep-alive interval plus 2.5 seconds, rounded up to a 250 ms check. That is
7.5 seconds by default or 3 seconds at 500 ms. The window shows a notice at the top left
with the elapsed time in whole seconds. Here is how it looks after eight seconds.

```text
No contact with HOST for 8 s
Typing will be sent when the link returns.
```

The number counts up from there and is accurate to about half a second. In a small window, the
notice shortens its second line and then leaves out the host. It disappears when contact returns.
You can still add or remove a bookmark locally. When space allows, the window shows the assigned
number, removal or error below the typing warning. Esc still goes to the session.
While a switch to another session is opening, the second line is
`Typing may be lost: a switch is opening.`, because the window can leave the silent session before
the tunnel resumes.
The client log has the warning `the tunnel to HOST lost contact`, and later
`the tunnel to HOST has contact again`.

A relay that is gone looks the same as a network outage if it could not close the connection: it got
SIGKILL, it crashed, the host ran out of memory or lost power, or the close was lost on the way.

The window accepts input while the notice shows. Esc goes to the session like any other key, so it
cannot cancel a switch that is opening until contact returns:

- If the tunnel resumes, the session receives the input typed meanwhile.
- If it does not, that input is lost. The reconnecting overlay replaces the notice after about 10
  minutes without contact, or earlier if a write to the tunnel stalls for 3 seconds. Time that the
  window's machine spends [asleep](#when-the-machine-sleeps) counts. If it has room, that overlay
  says `Any unsent typing was lost.` Ctrl+Shift+R and Ctrl+Shift+Q control recovery only there.

You do not have to wait. Close the window, which leaves the session running but
drops input that has not arrived. Once the host is reachable, open the session again with
`yinz terminal --remote HOST SESSION`. If the host restarted, add `--create` to restore the session.

To have a window start reconnecting sooner, set `remote_transport "ssh"` for windows you open later.
SSH takes about 60 seconds to detect a silent connection.

#### When the machine sleeps

A window attached through `ssh -L` reconnects as soon as its machine wakes. That includes a window
with `remote_transport "quic"` that fell back to SSH.

A QUIC window stays attached while the tunnel tries to resume. The relay waits up to
10 minutes for its client. If that limit could pass before the helper reports silence,
the window warns you on waking.

```text
Checking connection…
Typing may be lost.
```

Wait for the warning to clear before typing. The window still accepts input. If the
relay answers, the tunnel resumes. If the relay has timed out, the window reconnects
after the contact warning delay without an answer. It never replays keystrokes on the
new connection. When space allows, the reconnecting overlay says
`Any unsent typing was lost.`

If the helper reports silence before the timeout, the window shows the usual
[notice](#when-the-tunnel-goes-silent). Its number includes the time asleep, unless
the machine slept for less than 5 seconds. The number is also too high if the network was back for a
moment after waking, or if the window was hidden or throttled and read the tunnel's status late.
If the session ended or dropped the window during sleep, the window switches
to another connected session on waking or closes if none remains.

### Tailscale

A host's tailnet name works as HOST, for SSH and for the [QUIC tunnel](#quic-tunnel). `tailscale ping HOST`
shows whether Tailscale reaches the host directly or through a DERP relay. The tunnel has been
[checked over a direct connection](#tailnet-results). Its behavior over DERP has not been verified.

**Access rule.** The tunnel needs UDP ports 60000 to 61000 on the host, in addition to SSH's TCP port 22.
A tailnet policy that allows all ports needs no change. Otherwise, add a
[grant](https://tailscale.com/kb/1538/grants), with your own source and destination:

```json
{
  "src": ["group:dev"],
  "dst": ["tag:yinz-host"],
  "ip": ["tcp:22", "udp:60000-61000"]
}
```

In the older [`acls` syntax](https://tailscale.com/kb/1337/policy-syntax), add this next to the rule
for port 22:

```json
{
  "action": "accept",
  "proto": "udp",
  "src": ["group:dev"],
  "dst": ["tag:yinz-host:60000-61000"]
}
```

These rules follow Tailscale's documentation and have not been tried on a live policy. If the policy
drops the UDP packets, the window uses SSH after about 3 seconds, and the
[client log](#which-transport-is-active) says so.

**Tailscale SSH check mode.** An SSH rule with `"action": "check"` makes you
[reauthenticate in a browser](https://tailscale.com/kb/1193/tailscale-ssh) from time to time. Yinz runs
SSH without prompts and does not show the URL for that check. The window waits, then reports
`timed out waiting for the bootstrap ssh`: after about 10 seconds if you named no session, or about
60 seconds if you did. A reconnect that needs the check times out and retries in the same way.

- Run `ssh HOST` in a terminal first and complete the check. Connections then pass until `checkPeriod`
  ends, 12 hours by default.
- `"checkPeriod": "always"` does not work with Yinz, because one attach opens several SSH connections.
- If windows must reconnect unattended, use an `accept` rule, or the host's ordinary SSH server with keys.
- A tunnel that is already attached needs no SSH connection and is not affected. Reconnecting is.

**Tailscale SSH and the fallback.** The SSH fallback forwards a Unix socket. Before 1.104.4, that
forwarding in Tailscale SSH could give peers access to sockets meant only for root
([TS-2026-014](https://tailscale.com/security-bulletins#ts-2026-014)), so run 1.104.4 or newer on hosts
that use Tailscale SSH. Yinz has not been tested with Tailscale SSH.

## Configuration and session switching

The remote host resolves session configuration, layouts, plugins, working directories, and socket paths. Local configuration controls terminal-side behavior, such as keyboard protocol support. `--config` and `--config-dir` select local terminal configuration. They do not change the remote session.

Remote attach rejects `--index`, `--create-background`, `--force-run-commands`, layout overrides, data-directory overrides, and the `options` subcommand. Configure session behavior on the remote host before attaching.

A `SwitchSession` request from a keybinding or `yinz action switch-session` stays
on the same SSH host in the terminal client and in a native window opened
with `--remote`. It requires a name and rejects layout or directory overrides.
A native window can resume a live bookmark immediately with the settings of
its existing forward. A fresh same-host opening uses the current connection's
settings and can create or restore the named session.

The command palette can also [switch to another machine](#local-sessions-from-other-builds)
or create a new session there with an optional name. The palette prepares a
choice and commits it separately. See [native switching](native-terminal.md#session-bookmarks-and-switching).

## The SSH mark

The tab bar and the compact bar show the icon 🌐 after the host name to a client that reached the
session over SSH: `yinz attach --remote`, a native window opened with `--remote` (also on the
QUIC tunnel), and a client that switched to a session on another machine. The mark belongs to
the client, so others attached to the same session, and other viewers of a bar with
`shared true`, see their own. A switch to a local session removes it, and a recovered
connection keeps it.

Point at the icon to see how your client is connected. A tooltip then covers the part of the bar
beside the icon, and nothing in the bar moves. It says:

- `QUIC` if the connection goes through the [QUIC tunnel](#quic-tunnel), or `SSH only` if it does
  not.
- `echo prediction on` while the window draws typed text early (see
  [`predictive_echo`](native-terminal.md#predictive-echo)), or `echo prediction off`.

It follows the connection, for example when a recovered window returns to the tunnel or when a
reload turns `predictive_echo` off. A client from an older build, or a window opened with a forward
that Yinz did not make, gets only what is known, such as `SSH`. A narrow bar shortens the text. A
click on the icon does nothing. The tooltip needs `mouse_hover_bars` in the tab bar, and
`mouse_hover_plugins` in the compact bar. Both are on by default.

`yinz attach` typed in a shell that you opened with `ssh` has no mark, because that client
connects to a session on its own machine.

When space is short, the session name goes first, then the mark, and only then is the host name
shortened. The mark hides no tab, group, overflow arrow or button that the bar shows without it.
The exception is the tab bar while it shows a hint or the scroll position: a tab can then fold into
an arrow, or the new-tab button can go, until that ends. Folded tabs stay reachable through the
arrow. The mark does take space from what is at the right end, such as the swap layout, the
`Tooltip` hint and the keys of a nested session. At a few widths the mark depends on the input
mode, because the mode's name and keys take a different number of columns.

Where the mark after the host name would hide a tab, a group, an arrow, a button or the compact
bar's mode name, it takes the columns of the session name instead, and nothing else in the bar
moves. A session name of six columns or more is then shortened beside the mark, as in
`🌐 (fantastic-li…)`, and a shorter one is left out.

So over SSH a bar with a session name in parentheses has the mark, with two exceptions:

- The path of a nested session, such as `(parent ▸ child)`, is never left out for the mark, so a
  bar with one can lack the mark.
- In a very narrow compact bar the host name can be shortened, or have no room at all, while the
  session name is still shown. A shortened host name has no mark, even with a session name beside
  it.

Beside a [camera notch](native-terminal.md) and in tall tabs, the names have fixed columns, whatever
the tabs, the input mode, a hint or the scroll position. The mark can move tabs behind an overflow
arrow there, and they stay behind it when a hint or the scroll position comes or goes. In a bar of
several rows, the mark takes the place of the session name, which is shortened or left out as above,
where it does not fit after the host name. In one row the session name is always left out for it. If
the mark has room in neither place, the host name is shortened and keeps the mark.

A client or a session from an older build shows no mark.

## Local sessions from other builds

Local sessions share one socket directory per client/server contract version (`…/yinz/cv1/`). Builds with the same contract version list, attach to, and warp panes between each other's sessions. A build that only adds messages keeps the contract version, and gates the new messages on a capability each peer advertises.

Switching sessions across machines from the session palette needs a client that advertises session requests. The terminal client and interactive native windows of this build do. Native runs with `--headless`, `--record` or `--duration-secs` do not. A client from an older build can still open the palette. It lists the current server's running and saved sessions and switches between them in place. Reattach with a current Yinz build to see local and remote destinations.

If a switch to another machine fails, the palette stays open with the reason and asks every machine for its sessions again. Until a machine answers, its earlier sessions stay listed as **Not confirmed** and cannot be chosen. If the machine cannot be reached, choosing one of them asks again.

**Find tab…** and **Find pane…** list the current server's sessions only. A tab or pane in another session is confirmed with that session before the client leaves. A running session whose server was started by a build without tab confirmation refuses the selection and names the older build, and the client stays attached. **Switch session…** still reaches it.

## Disconnects and errors

Detach normally to leave the remote session running. To reattach, run the same attach command again.

After its first render, the terminal client (`yinz attach --remote`) automatically reconnects through sleep, network changes, and outages. The last screen stays visible with a local status row showing the host/session, attempt number, next retry, and “Ctrl-C to cancel.” The row follows terminal resizes. Keyboard, paste, and mouse input received during recovery is discarded. Ctrl-C cancels locally, restores the terminal, and exits with status 130.

The first retry starts immediately. Further retries wait 1, 2, 4, 8, 16, then 30 seconds, with ±20% jitter and a 30-second maximum delay. Each attempt shares a 30-second deadline across bootstrap, forwarding, probing, and attachment. Backoff resets after 60 seconds of healthy attachment. SSH keepalives still use a 15-second interval and allow three unanswered requests. SSH gives up when a fourth would be due, so it takes about 60 seconds from the last answer to detect a silent network failure before recovery starts.

Recovery attaches to the active host and session, following session renames and picker handoffs. It never creates or resurrects a session, even when the original command used `--create`. A replacement is installed after its first render is ready, then fully repaints and receives the current terminal size and negotiated capabilities. It uses normal attachment focus selection, also after a session update has restarted the client.

Retries continue indefinitely for connection refusals, network failures, timeouts, and unknown SSH failures (whose diagnostics are retained in the client log). Confirmed authentication, host-key, compatibility, installation, forwarding-permission, and missing-session errors stop recovery with a diagnostic. Explicit server exit, detach, and session-switch messages retain their normal behavior. Initial attachment failures still exit normally without automatic retries. Remote panes have [a separate reconnect policy](#remote-panes-after-a-lost-connection).

### Remote panes that are still connecting

Input typed or pasted into a pane opened with `--remote-host` before its host has answered is kept and reaches the program in order once the pane is connected. The window does not wait for it: other panes, tabs and shortcuts keep working meanwhile.

### Remote panes after a lost connection

A pane opened with `--remote-host` in a local session keeps its process running on that host while the connection is lost. The pane says that it is disconnected and tries again after 0.25 seconds, then waits up to 10 seconds between tries. It does not end, and its command is not run again. Input typed while it is disconnected is discarded.

The connection to a host goes through a broker process there. A new remote pane needs a supervisor control socket so the broker can find it after a crash. If the socket cannot be created, the command does not start. Check that `YINZ_SOCKET_DIR` on the host is writable and its path is short enough.

If the broker crashes, the panes go on running, and the next connection to the host starts a new broker that finds them again. Output that the old broker had not delivered can be missing then. The pane says so, with the least that was lost.

After 30 minutes the pane stops trying by itself and shows the last error. Press Enter to start over. The key only starts the reconnect and is not sent to the process.

The host ends a process that no session has held for 30 minutes, also when no broker runs there. Listing panes or restarting the broker does not restart the 30 minutes. If the process has ended when the pane reconnects, or the host restarted, the pane says that the host no longer has it and ends like a pane whose command exited.

Closing a disconnected pane leaves the process running on the host until those 30 minutes are over. `yinz pty-host list --host HOST` shows it, and `yinz pty-host adopt --host HOST TOKEN` puts it back on screen. If the lost connection still counts as attached on the host, `adopt` first asks the session behind it for an answer, and takes the pane over after 15 seconds without one. This check needs a current Yinz on both machines.

If the broker cannot reach every pane supervisor, the list may be incomplete. You can still adopt a listed pane. If yours is missing, retry discovery with `list` or `adopt` and check the host before starting the job again.

**Panes started by v0.1.2 or v0.1.3** have no broker token on the supervisor. After a broker crash, a new broker can recover them on Linux if it can read the token from the running program's environment. On macOS or when that environment is unreadable, remote discovery can stay incomplete. The old supervisor has no 30-minute expiry of its own. Log in to the host, open a Yinz session there and run `yinz pty-host list`. Use the local ID it shows in `yinz pty-host adopt ID` to take over the pane.

Once a local session adopts an older pane, the broker leaves it for local recovery even if that session disconnects. If the old supervisor keeps buffering output during handoff, remote discovery can take another attempt. Retry with `yinz pty-host list --host HOST` before restarting the command.

A program that does not read its input leaves what you type or paste waiting on the way. That input does not hold up closing the pane or moving it to another session. It is discarded, and after a move the session that had the pane says how much. After a lost connection, the pane says how much input may not have arrived.

A session whose pane was adopted by another one does not take it back, for example when a laptop wakes up after its pane was moved to a desktop. Its pane says that it was adopted, stops trying, and can be closed without ending the process. If the other session is gone as well, use `adopt` to recover the process. This needs a current Yinz on the host and in the session that lost the pane. With an older one, that session can get the pane back while the other one is disconnected.

A disconnected pane cannot be moved to another session, and it holds up a session update, because neither can hand over a process that they cannot reach. The error names the host. Asking for either starts another reconnect if the pane had stopped trying, so try again once it is back, or close the pane.

### Errors

| Error | Action |
| --- | --- |
| Compatibility mismatch | Install matching Yinz versions on both machines. The error reports this machine's Yinz, contract, and bootstrap versions, and the peer's when it can report them. An older peer without bootstrap versioning is named as such. |
| Authentication or host-key failure | Verify `ssh HOST yinz --version` with the same account and SSH configuration. |
| `timed out waiting for the bootstrap ssh` | SSH did not finish in time. Run `ssh HOST yinz --version` in a terminal to see what it waits for. If it shows a URL, complete the check there; see [Tailscale SSH check mode](#tailscale). |
| Remote Yinz missing | Add the remote Yinz installation to the noninteractive SSH command's `PATH`. |
| Session missing | Check the name. To explicitly create or resurrect it, start a new attachment with `--create`; recovery never does this. |
| Session unresponsive | Inspect the server on the remote host. Yinz will not replace its socket. |
| Forwarding failure | Check `AllowStreamLocalForwarding`, SSH key restrictions, and access to the remote session socket. |
| Invalid endpoint response | Remove stdout output from noninteractive shell startup files. The bootstrap command must return only JSON. |

Each client uses a private forwarding socket outside local session discovery. On failed recovery attempts, detach, startup failure, or client exit, Yinz removes that socket and terminates its owned SSH process.

## Verification

Run these commands from an isolated worktree:

```sh
cargo x test -p yinz-client
cargo x remote-test --build
cargo x remote-test --test -- --exact remote_client_ssh::remote_client_reconnects_after_repeated_network_cuts
```

A forwarded headless consumer assembles a chunked 100 MiB Kitty image from a
remote session, with its frames bounded by the IPC limit:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact tests::native_media_ssh::sequential_ssh::forwarded_viewer_assembles_a_chunked_100_mib_image
```

A native window recovers its forward after the link is cut, keeps the session, its
geometry and images, never resends offline input and never recreates a killed session.
The first two cases need only Docker. The signal case also needs a graphical desktop:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::forwarded_window_recovers_after_network_cuts
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::forwarded_window_never_recreates_a_killed_session
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::signal_during_recovery_releases_forwards
```

The SSH suite uses a Linux container and real local clients. Run it on a macOS host to verify a macOS client against Linux. Linux-only results do not establish macOS compatibility.

### Slow links

The SSH fixture can also imitate a slow link. A profile shapes the far
container's own network interface, separately in each direction, for TCP and UDP:

| Profile | Round trip | Loss each way | Rate each way |
|---|---|---|---|
| `Clean` | unshaped | none | unshaped |
| `Rtt150` | 150 ms | 1% | 512 kbit/s |
| `Rtt500` | 500 ms | 5% | 128 kbit/s |
| `Cut` | none | 100% | none |

Rates include the Ethernet header. `Cut` drops packets silently and leaves
connections open. Disabling the Toxiproxy entry, as `with_link_down` does, closes
them instead.

A test applies a profile with `yinz_test_support::remote_link`:

```rust
let mut link = LinkProfile::apply(&repo_root(), Profile::Rtt150)?;
link.set(Profile::Cut)?; // in place, without passing through a clean link
drop(link); // clean again; also after a panic or a killed test process
```

`with_link_profile(root, profile, |link| ...)` is the closure form. The fixture
has one link, so these tests must run one at a time.

The `link_profiles_ssh` tests measure the profiles from the host: round-trip time
over UDP and TCP, and loss, UDP rate and TCP goodput in each direction. They also
check that SSH on port 2223 is shaped, that a cut passes nothing either way, that
a panicking or killed test leaves the link clean, and that the shaping stays
inside the container:

```sh
cargo x remote-test --build
cargo x test -- -p yinz-server --test remote_pane_ssh --run-ignored only -j 1 -E 'test(/^link_profiles_ssh::/)' --no-tests fail
```

A test of the pacing on such a link runs `yes` in a remote session at 100x30 and
200x50, presses Ctrl-C at five points in the flood, prints how long each prompt took,
and fails if either median reaches 2 s:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact tests::native_pacing_ssh::sequential_ssh::ctrl_c_during_a_flood_shows_the_prompt_within_two_seconds
```

Another shows a 2 MiB image of random pixels on that link and types while it loads.
It prints how long each key took to appear, and fails if the image completes before
one of them does:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact tests::native_pacing_ssh::sequential_ssh::typed_text_appears_while_an_image_loads
```

Two tests type the same keys in a remote window with
[`predictive_echo`](native-terminal.md#predictive-echo) on and off, one over SSH and one through the
QUIC tunnel. With it on, every key after the first echoed one must be drawn before the session answers. Nothing may be
drawn of a password typed at `read -s`, and the final screens and the input the program read must be equal.
Because loss is random, the tests check only this order, and print the times:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::predicted_text_over_ssh
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::predicted_text_over_quic
```

One run on 2026-12-23, with 23 keys per row. The time is from the key press until the text is in the rows the
window draws. The window had no display, so the time until the next display frame comes on top:

| Transport | `predictive_echo` | Median | Range |
|---|---|---|---|
| SSH | `false` | 163 ms | 162 to 670 ms |
| SSH | `true` | 0.2 ms | 0.1 to 0.3 ms |
| QUIC | `false` | 182 ms | 180 to 349 ms |
| QUIC | `true` | 0.2 ms | 0.1 to 0.2 ms |

Three ignored tests type into the installed, signed-in Claude and Codex, which no container has. They run the
programs, a session, the relay, the helper and a native window without a display on this computer, in directories of
their own. A proxy in the test gives the tunnel's datagrams the values of `Rtt150`. Each test submits two short prompts:

```sh
cargo x test -- -p yinz --run-ignored only -j 1 -E 'test(/composer_live::/)' --no-tests fail
```

They fail if anything is drawn that was not typed, print the figures of each case, and leave the rows in
`target/composer-live/`. The programs keep their usual history in the home directory, and Claude can note there that
the empty directory is trusted. One run on 2026-12-23 with Claude 2.1.357 and Codex 0.180.0, whose median round trip for
an echo was 184 ms, had nothing wrong on the screen:

| Interface | Letters drawn at the key press | Drawn text that vanished and came back |
|---|---|---|
| Claude, inline | 257 of 263 | never |
| Claude, full screen | 256 of 263 | never |
| Codex | 241 of 263 | 4 times, each at a line that wrapped |

Every first letter over the placeholder was among them, except after Esc and `Ctrl+j`, after `?` in Claude, in one
Codex message typed a second after a wrapped one was deleted, and in three messages typed 1.4 to 2.3 seconds after
Enter. For those the server's count of the Enter was probably still behind a repaint of the screen: with a stand-in
program, a repaint of about 35 KB took over half a second at 512 kbit/s and delayed the count in the same way.

This differs from a real link: the delay is the same for every datagram, SSH is a stub, both ends share one computer,
and there is no display. Claude's answer was short, so most of the text typed during output was typed into Codex.

A test of the [QUIC relay](#quic-tunnel) starts one over SSH, connects the helper to it
and exchanges 4 KiB payloads with a real session over one stream. It cuts the link until
an SSH connection with Yinz's keepalive options has given up, about a minute, and brings
it back with another client address. The SSH connection that started the relay has ended
before the helper connects. The test fails if a payload is lost, repeated or changed, if
new ones take longer than 15 s to arrive after the cut, or if closing the helper does not
end the relay and leave the session running. It prints when SSH gave up and how long the
stream took to resume:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact quic_tunnel_ssh::a_stream_survives_a_cut_longer_than_ssh_keepalive_and_a_new_client_address
```

Through nextest, that test runs `target/debug/yinz` as it is, so run `cargo x build`
first. `remote-test --test` builds it.

Through nextest, every test in `remote_pane_ssh` takes the fixture lease itself
and fails unless the fixture was built from the current clean commit, so rebuild
after each commit. While developing on a dirty tree, use
`cargo x remote-test --test -- link_profiles_ssh::`, which holds the lease for the
tests and does not check the commit.

The `quic_` tests attach native windows through the [QUIC tunnel](#quic-tunnel) and through each
fallback that the far host can cause. Run each by name, for example:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::quic_create_attach_detach_and_reattach
```

The others are `quic_type_and_resize_in_a_window`, `quic_recovers_after_the_helper_is_killed`,
`quic_recovers_after_the_relay_is_stopped`, `quic_blocked_udp_uses_one_ssh_forward`,
`quic_without_a_free_port_uses_one_ssh_forward`, `quic_on_an_older_host_uses_one_ssh_forward` and
`quic_cancelled_during_the_helpers_attempt_leaves_nothing`. This one checks the relay command's hold
and release through a real SSH server, and that an unused relay ends by itself:

```sh
cargo x remote-test --test -- --exact the_quic_relay_outlives_the_ssh_that_started_it_and_ends_without_a_client
```

Two more take a window through an outage on `Rtt150`. The first takes about 1.5 minutes. It cuts the link
for 75 seconds, longer than SSH lasts, and brings it back with another client address. The window must keep
its tunnel, show what the session drew meanwhile, and deliver the keys typed before, during and after the
cut once and in order:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::quic_window_survives_a_cut_and_a_new_address_on_a_slow_link
```

The second takes about 11 minutes, because it waits for the real limit of 10 minutes. The window must stay
attached until then, and the relay must end by itself. Once the link is back, the window must attach to the
same session through a new tunnel, and keys typed during the outage must not arrive late:

```sh
cargo x remote-test --build
cargo x remote-test --test -- --exact tests::native_terminal_remote_ssh::sequential_ssh::quic_window_recovers_over_ssh_after_an_outage_past_the_relays_limit
```

Both print the times they measure. Through nextest they take the fixture lease themselves, need a fixture
built from the current clean commit, and run `target/debug/yinz` as it is. See
[Outage results](#outage-results).

Host traffic reaches the far container through Toxiproxy (TCP) or the `link-relay`
service (UDP). Give a new host-facing port an entry in one of them. A port
published on `remote` itself bypasses the shaping under rootless Podman.

`link-relay` also publishes UDP ports 60000 to 60003 on 127.0.0.1, for QUIC relays on the
far container. The numbers match because a client connects to the port that the relay
reports. It is not the whole range up to 61000, because that would leave no port for the
relays that other tests start on this host. A relay takes the lowest free port, so four
are enough for one test at a time. `link-relay-2` leads to the same four ports from
127.0.0.1:2230 to 2233. It is a container of its own with its own IP address, so a client
that moves from one to the other changes its address as the relay sees it. All these ports
must be free on this host. So must UDP port 61000 on 127.0.0.1, which two of the `quic_` tests hold
to imitate blocked UDP.

The container engine's kernel needs the `netem`, `tbf`, `prio` and `ingress`
queueing disciplines, the `matchall` classifier and the `mirred` action. Without
them these tests fail with the error from `tc`, and other remote tests are
unaffected. Only `remote` has `NET_ADMIN`, which covers its own network namespace.
Linux may load the stock modules on first use. No device, rule or queueing
discipline is added to the host.

### Sequential updates

The Linux sequential update regressions attach one client to a local session and
another client to a separate SSH session with the same name. Both clients share
one disposable executable and builtin directory. Build the pinned newer release
fixture once, then select either order:

```sh
cargo x remote-test --build --update-fixtures
cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::local_then_remote
cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::remote_then_local
```

`--update-fixtures` copies the same sources into
`target/remote-test/update-release-host` and `target/remote-test/update-release`,
each with its own real `target/` directory. It builds a newer Cargo-stamped
prerelease natively for local preparation and client reexec, and in Debian for
the SSH guest and its preparation worker. Both candidates have the same version
and wire contracts; the host need not run Debian-linked binaries. Published
release downloads are not required. With `--native`, only the host checkout is
built and its artifacts are also used in the guest, so the host binary and worker
must run with Debian 13's libraries. Candidates are checked in their respective
environments before fixture paths are saved. Tests seed pinned release preparation
receipts using the production installation transaction, then request the production
coordinator through each running server. Release discovery and downloading are excluded;
running/installed version decisions, client reexec, SSH reconnection, retained
builtins, readiness, commit, and installation claim cleanup are exercised.

### Switching between machines in a native window

These cases move one window between machines from the command palette. The window runs without a
display, from the `native_restart` example. The second host is a second alias for the same container
with its own home, cache and sockets. They cover a switch from a local session to an SSH host and
back, two hosts with the same session name, a switch that is cancelled or that fails because the
link is down, and an in-place update of the host that the window moved to:

```sh
cargo build --example native_restart
cargo x remote-test --build --update-fixtures
cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::native_switch::switches_from_local_to_remote_and_back
cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::native_switch::switches_between_hosts_with_one_session_name
cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::native_switch::cancelled_and_failed_switches_keep_the_current_session
cargo x remote-test --test -- --exact live_update::tests::client_update_real::sequential_ssh::native_switch::update_after_a_switch_restarts_in_place_on_the_new_host
```

`src/unit/native_switch.rs` has the cases that need no container.

### Sleep and wake

For sleep/wake verification on both Linux and macOS, attach to a session that prints a recognizable marker, sleep the client machine, and wake it after the SSH connection has expired. Verify the local status, a full replacement repaint, and continued input in the same remote process. Also change networks while attached and cancel an outage with Ctrl-C. These manual checks complement the SSH proxy tests.

Repeat it in a native window with `remote_transport "quic"`, once with a sleep of under 10 minutes and once with a longer one. After the short sleep, the window must accept input without ever showing the reconnecting overlay. It may briefly show `No contact with HOST for N s`, and N must include the time asleep. After the long one, it must reconnect within seconds of waking. See [When the machine sleeps](#when-the-machine-sleeps).

This procedure for a native window over QUIC has not been run yet, on Linux or on macOS. See
[Outage results](#outage-results) for what has been tested instead.

### Tailnet check

To repeat the check, use a host of your own with the same Yinz version. DIR is a configuration
directory whose `config.kdl` sets `remote_transport`:

```sh
tailscale ping HOST
yinz --config-dir DIR terminal --remote HOST yinz-check --create --headless --duration-secs 30 --record FILE
# meanwhile, in another terminal:
ssh HOST ss -lun
ssh HOST yinz --session yinz-check action write-chars hello
# afterwards:
tailscale ping HOST
ssh HOST yinz kill-session yinz-check
```

A headless window shows nothing and takes no input. Its recording is binary and stores each character
in a cell of its own, so `grep` does not find text in it. Leave out `--headless` to see the window.

The cases below that were not tested need a firewall rule on the client. **These commands have not been run.**
They need root and `nft`, and interrupt other UDP traffic to the host. The first command removes the
rule after 15 minutes if you do not. For DERP, use the host's physical addresses (not its tailnet
address), and repeat `tailscale ping HOST` until it says `via DERP`:

```sh
sudo systemd-run --on-active=15min nft delete table inet yinz_check
sudo nft -f - <<'EOF'
table inet yinz_check {
    chain output {
        type filter hook output priority 0;
        ip daddr HOST_PHYSICAL_ADDRESS meta l4proto udp drop
    }
    chain input {
        type filter hook input priority 0;
        ip saddr HOST_PHYSICAL_ADDRESS meta l4proto udp drop
    }
}
EOF
sudo nft delete table inet yinz_check    # when done
```

Add the same rules with `ip6` if the host also has a physical IPv6 address. For a path change during one
attachment, use `--duration-secs 300`, and add and delete the table while the window is attached. To
imitate a missing tailnet rule, use only the output chain, with this rule instead:

```text
ip daddr HOST_TAILNET_ADDRESS udp dport 60000-61000 drop
```

#### Tailnet results

Checked on 2026-12-22 with Yinz 0.1.2-alpha.47 (commit `906edd461`, `dev` profile) and Tailscale 1.106.6
on both ends. The client ran Pop!_OS 24.04 and the host CachyOS, with its ordinary OpenSSH server.
`tailscale ping` reported a direct connection of 2 to 6 ms throughout. Every window was headless and
created its own session. Each time is from a single run and says when the first frame was recorded.

| Case | Path | Transport used | Outcome | First frame |
|---|---|---|---|---|
| A. `"quic"` | direct | QUIC tunnel | Attached. The relay listened only on the host's tailnet address, port 60000. No SSH process was left. | 1.5 s |
| A. `"ssh"`, for comparison | direct | SSH | Attached. | 1.4 s |
| B. `"quic"` through a relay | DERP | not tested | Tailscale never chose DERP by itself, and nothing was changed to force it. | |
| C. Direct to DERP and back while attached | both | not tested | Needs a firewall rule, as B does. | |
| D. UDP 60000-61000 blocked | direct | not tested | Not tested on the tailnet. The Docker test `quic_blocked_udp_uses_one_ssh_forward` covers blocked UDP. | |
| E. ProxyJump, inner name unknown to the client | direct to the jump host | SSH | Fell back at once: `cannot be resolved here`. No relay was started. | 1.8 s |
| E. ProxyJump, inner address `127.0.0.1` | direct to the jump host | SSH | Fell back: `did not answer within 3s`. The unused relay was gone afterwards. | 5.2 s |
| E. `--config` with `"ssh"`, `config.d` with `"quic"` | direct | QUIC tunnel | The drop-in overrode the file. | 1.6 s |
| E. `--config-dir` with `"ssh"`, same drop-in in the usual directory | direct | SSH | The drop-in was not read. No fallback warning. | 1.4 s |
| E. `--config` with `"ssh"`, no drop-in | direct | SSH | No fallback warning. | 1.4 s |

In the ProxyJump cases the host was its own jump host. In every tested case, text entered on the host with
`yinz --session NAME action write-chars` appeared in the window's recording, and closing the window left the
session running and no tunnel, relay or SSH process of that window. No tested case failed.

Not tested over a tailnet:

- DERP, a change of path while attached, and blocked UDP (cases B, C and D);
- a graphical window, and input typed in a window: a headless window takes none;
- macOS on either end;
- a real tailnet policy that denies the UDP ports;
- Tailscale SSH, including a live check. The description of [check mode](#tailscale) comes from the source,
  Tailscale's documentation, and an `ssh` stand-in that printed a URL and waited, run with Yinz
  0.1.2-alpha.45.

#### Outage results

Checked on 2026-12-22 with Yinz 0.1.2-alpha.48 (commit `a6eedddc5`, whose product code is that of
`ced56fc90`) on Pop!_OS 24.04, x86_64. The outages were emulated: window and session ran on one machine, with
the session in a container, and the kernel dropped every packet between them. The link had the profile
`Rtt150` (150 ms, 1% loss each way, 512 kbit/s) before and after each cut. The windows ran the production
window code without a display. Commands are in [Slow links](#slow-links).

| Case | Runs | Outcome | Measured |
|---|---|---|---|
| Cut of 75 s, new client address | 3 | The window kept its socket, helper and relay, and did not try to reconnect. It showed what the session had drawn during the cut. | Current screen and all input 1.4, 1.6 and 1.7 s after the link returned |
| Cut past the limit of 10 minutes | 1 | The window stayed attached until the limit, and the relay ended by itself. While the link was still cut, the first attempt to reconnect failed. The second one attached to the same session through SSH and a new tunnel, and the window showed the current screen. | Notice after 2.6 s, reconnecting after 599 s, relay seen to be gone at 606 s, attached again 6.1 s after the link returned |

Typed input:

- **Cut of 75 s.** The session received the keys typed before, during and after the cut once and in order.
- **Cut past the limit.** The keys typed during the outage were lost, and did not arrive after the reconnect.
  The session received the keys from before and after it.

The new address was that of another container in front of the relay. The client's own network did not change.
The times are observations on one machine, not limits.

Not run for the outage check:

- closing a laptop for 5 minutes and opening it again;
- changing from one Wi-Fi network to another while attached;
- an outage of over 10 minutes on real hardware;
- the two cuts above with macOS on either end.

`remote_transport "ssh"` stays the default until these have been done.

#### macOS test results

Checked on 2026-12-22 at commit `651b8896d` on macOS 27.3, arm64, with Rust 1.100.1 (#1061). These are
automated tests on one machine. The tunnel ran over loopback, and local programs stood in for SSH.

| Command | Result |
|---|---|
| `cargo x test -- -p yinz-tunnel` | 83 passed, then 6 more runs of all 83 passed |
| `cargo x test -- -p yinz -p yinz-client -p yinz-native-terminal -p yinz-process --no-fail-fast -E 'test(quic) \| test(tunnel) \| test(relay)'` | 67 passed |
| `cargo x test -- -p yinz --test remote_tunnel` | 9 passed |

They cover the relay and helper processes, attaching through a tunnel, the fallback to SSH, cuts that a
proxy on loopback emulates, and restarting a native window. They do not cover sleep, a change of network, a
real link, a tailnet or a real SSH server on macOS.

### Native inventory

The native inventory checks use the SSH fixture built from the current clean
commit. Setup, test and cleanup reserve UDP port 2223 on IPv4 loopback for
exclusive use of the fixture across local accounts. Setup records the checkout, commit, executable SHA-256 and a guest
nonce. Each case verifies that identity through the fixture alias before and
after its run. The signal case opens the graphical CLI and needs a working
Linux display or macOS desktop. The polling case uses a display-free window.
Run these two cases with the exact nextest selections below. Each case takes
the fixture lease itself. Passing its name to `remote-test --test` prints the
corresponding command and exits with an error.

```sh
cargo x remote-test --build
cargo x test -- -p yinz --bin yinz --run-ignored only -j 1 -E 'test(=tests::native_terminal_remote_ssh::inventory_ssh::window_polls_inventory_over_ssh)' --no-tests fail
cargo x test -- -p yinz --bin yinz --run-ignored only -j 1 -E 'test(=tests::native_terminal_remote_ssh::inventory_ssh::graphical_cli_reaps_inventory_ssh_on_signal)' --no-tests fail
```
