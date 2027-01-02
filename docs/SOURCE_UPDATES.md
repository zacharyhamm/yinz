# Update a session from local main

For ordinary releases, see [Update while programs run](features/sessions.md#update-while-programs-run).
[Recovery](#recover-an-interrupted-update) covers both release and source updates.

## Build from a checkout

Choose **Update Yinz from local main…** in the Sessions palette. This action
appears for a registered project named `yinz` with Git origin
`github.com/zacharyhamm/yinz` (SSH or HTTPS). On the **server host**, check out
a clean local `main`, optionally in a separate worktree. Yinz pins the committed
tip and builds an isolated snapshot. It never fetches or includes local edits.
A source update can replace a build of the same version.

Every participant needs Linux x86_64 or aarch64 and source-update support.
Install the following on the server before starting.

- Git, stable Rust, Cargo and the Rust targets for participating CPUs
  (`x86_64-unknown-linux-gnu` and/or `aarch64-unknown-linux-gnu`).
- C/C++ build tools, Make, CMake, Perl, pkg-config, `protoc`, `cargo-zigbuild`,
  Zig, Python 3.12+, `file` and `readelf`.
- Enough free space for the snapshot, builds, archives and backups.

Yinz builds each target once in a server pane and transfers verified artifacts
to participants. Closing the pane cancels compilation. Successful builds close
it automatically. Check **Yinz update status** or the server's
`<data-dir>/updates/<operation>/source/build.log` for progress or failure.
A finished update, failed or not, keeps this log and removes its snapshot and
builds once compilation has stopped. The next update retries any failed cleanup.

To package the current checkout without installing, run
`cargo x source-build <target>`. The archive is `dist/yinz-<target>.tar.gz`.
If the host lacks mold, prefix the command with `CARGO_ENCODED_RUSTFLAGS=''`.

## Transfer

Work can continue until staging finishes. **Input during the announced
handoff pause is discarded.** Before transfer, quitting cancels the update,
and a disconnected or unresponsive client can be left out. A remote pane
with a [lost connection](REMOTE_SESSIONS.md#remote-panes-after-a-lost-connection)
blocks transfer until it reconnects or closes.

- Upgrade incompatible clients before starting. A new client whose target
  wasn't built can stop preparation. Unsupported late arrivals can be detached.
- A rename during staging is allowed. If the staged version can't restart a
  window under the new name, start a new update using that name.
- A session save can delay transfer by up to two minutes before rollback.
  Rollback restores clients' tabs, focus and modes. If a local supervisor
  died, its pane returns as exited with its last screen and command.
- Project assignments and agent kinds follow the session. Updates from
  v0.1.4 and earlier import open panes and tabs once. Downgrading to a
  name-based version can expose older assignments or none.

## Native windows

Interactive local and [remote windows](native-terminal.md#remote-windows)
restart in place with their original client identity. Each installation gets
its own artifact. Both the running window and staged executable must support
native source updates. Remote windows also require remote resume support.
Close or upgrade incompatible windows before retrying.

Detach embedded, `--record`, `--duration-secs` and `--headless` clients for
the update. A hidden bookmark disconnects during inventory and keeps its
saved number. See [release updates](native-terminal.md#release-updates) and
[native restart](native-terminal.md#native-restart). Desktop acceptance
covers local x86_64. Cross-building alone doesn't validate mixed-CPU setups.

## Recover an interrupted update

**Keep the journals and staged files. Avoid `kill-session` while recovering.**
It can terminate surviving programs. For custom paths use the original
`--data-dir` and, for session recovery, the original `YINZ_SOCKET_DIR`.

| Interrupted operation | Command |
| --- | --- |
| Installation only | `/path/to/installed/yinz --data-dir /original/data update --recover` on the installation host |
| Running session | `yinz update --recover --session SESSION` on the server host, using the name at update start |

For an installation, use the executable that owns the update claim. Recovery
needs its journal. If startup reports a missing, unreadable or malformed
record, have the installation owner inspect the reported paths and permissions.

For a session, wait for any busy participant to finish preparation. Recovery
keeps the original operation and release channel or source commit. Before
handoff, failures normally roll back. After handoff, recovery finishes the
committed update even if the new session has ended. If only the build was
interrupted, wait for the reported worker or compiler to exit and request
another update. Nothing was installed.

The operation directory contains `journal.json`. Treat `snapshot.json` as
sensitive because it includes terminal scrollback. Completion or rollback
removes that snapshot. A later update retries any failed cleanup.

### When nothing is left to restore

If the server died and no programs survive, recovery can roll back the
installation and end the update as failed. Run `yinz attach SESSION` to
restore the saved layout, using the name recovery prints. Finished panes
can be lost if the snapshot was incomplete or the name has been reused.

### When recovery is refused

If a supervisor is unreachable, reconnect and retry. **A remote host keeps
an unclaimed process for only 30 minutes.** After that, recovery is refused.

If the server died before saving all panes or crashed during pane takeover,
recovery can be blocked while programs still run or their state is unknown.
From another session, rescue survivors first.

```sh
yinz pty-host list
yinz pty-host adopt ID
```

For a remote program, add `--host HOST` to both commands within the retention
window. Retry recovery once local programs have ended. A remote pane can
keep the update open if the server can't confirm its program ended.

### When another session has the name

Rename the other session and recover immediately.

```sh
yinz --session NAME action rename-session NEW_NAME
yinz update --recover --session NAME
```

Until recovery succeeds, avoid killing either name. Orphaned programs can
inherit the rename.

### Installations on other hosts

An unreachable installation needn't hold up the session. If only staged,
its next update or `yinz update --recover` there clears staging. For a
client on v0.1.2 or older, attach it to a session on the same server host
and update that session.

If the installation already changed, the next session update with that
host attached reconciles it. To do so sooner, run session recovery on the
server. **Copy the command it prints for each host exactly**, including
`--committed OPERATION` or `--rolled-back OPERATION`. Only the server knows
the outcome. Guessing can delete a needed backup or undo a committed update.
The command can remain listed until that installation next participates.
