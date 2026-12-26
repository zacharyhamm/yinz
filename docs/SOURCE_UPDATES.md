# Update a session from local main

The Sessions palette offers **Update Yinz from local main…** when the project
registry contains a project named `yinz` whose Git origin identifies
`github.com/zacharyhamm/yinz`. HTTPS and SSH origin spellings are accepted.
The ordinary **Update Yinz…** action continues to select the latest stable release.

Source updates use the committed local `main` on the **server host**. That branch
must have a clean checkout, which may be a separate Git worktree. The updater
rechecks the registry and origin, pins the commit, and extracts an isolated
snapshot. It never fetches, pulls, changes branches, or includes working changes.
Both executable and builtin plugins come from that snapshot.

Every participant must run Linux x86_64 or aarch64. Attached clients must advertise
source-update support; upgrade older clients first. The pinned source must also
contain source-update support. Unsupported participants or staged executables
are refused before installation publication. Native windows take part too; see
[Native windows](#native-windows).

Install these prerequisites on the server before invoking the action:

- The stable Rust toolchain, Cargo, and `rustup` targets for each participating CPU.
- The usual Yinz native build tools, including a host C/C++ compiler, Make, CMake,
  and pkg-config, for dependency build scripts.
- `cargo-zigbuild`, Zig, `protoc`, Python 3.12 or newer, `file`, and `readelf`.
- Git and sufficient disk space for an isolated source snapshot, builds, archives,
  and the existing updater's installation backups.

For example, a mixed x86_64/aarch64 session needs both
`x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` Rust targets.
The updater reports missing prerequisites; it does not install them.
`cargo x source-build <target>` is also available to build and package the current
checkout directly. It writes `dist/yinz-<target>.tar.gz` and never installs it.
The palette clears native linker flags before compiling the build driver. A direct
`cargo x` invocation still follows the checkout’s Cargo linker configuration; on
a host without mold, use `CARGO_ENCODED_RUSTFLAGS='' cargo x source-build <target>`.

Compilation appears in a server-host command pane. Successful builds close that
pane before migration. Failed, interrupted, or terminated builds retain it and
its log. Manually closing the build pane also fails the operation and stops its
compiler processes. No client compiles the source or downloads its
artifacts from GitHub.

The coordinator builds each required target once and transfers bounded chunks
through the existing authenticated update connections. Receivers validate offsets,
length, archive and executable SHA-256 digests, architecture, and protocol
capabilities. Equal package versions still perform source replacement. Readiness
checks compare the running executable's digest with the pinned artifact.

Installation, terminal adoption, client re-exec, rollback, and explicit client
recovery use the ordinary in-place updater. Source updates retain terminal process
identities and per-client state. Clients attached when the operation starts are
checked before the build and again before preparation; an unsupported one stops
the operation before anything is published. A client that attaches later without
source-update support is disconnected from the session instead, and the operation
continues without changing its installation. A newly attached client whose target
was not built stops preparation before publication. The session stays usable until
every installation is staged, so clients and remote panes opened meanwhile are staged
too, and the session can be renamed. A client that detaches before the transfer is left
out: its own installation is not published, and the next update on its host discards what
was staged there. The coordinator checks that every client still answers before it pauses
the session, and again right before it asks one to publish. One that does not, because its
machine is asleep or its link is dead, is detached and left out in the same way. Quitting the session ends the operation without publishing anything.
A save of the session that is still being written, on a busy disk for example, holds the transfer
up for as long as two minutes before the update is rolled back.
A rollback returns the clients that stayed attached to their tabs, focused panes and modes, at the
size their terminals have by then. If the process that supervises a local pane died during the
transfer, only that pane is lost: it returns in its place as an exited pane with the screen it last
showed, a notice and its command, and every other pane goes on running. If a supervisor still runs
but cannot be reached, or a remote pane's host cannot, nothing is given up. The session stays paused
and the update stays recoverable: run `yinz update --recover --session SESSION` once it can be
reached again. A remote pane's host has to be back within 30 minutes. It ends a process that no
session has held for that long, and every later recovery is refused. A new server that crashes
before it has taken over the session is rolled back by the same update, without a recovery command.
The exception is a crash while it was taking over a pane. The pane's latest output may be lost then,
so the update stops, and recovery is refused while a program of the session still runs. See
[Recover an interrupted update](#recover-an-interrupted-update).

Project assignments and registered agent kinds follow a session through an update and a rollback.
Up to v0.1.4 they were stored by the session's name. The first update from such a version copies
them for the panes and tabs that are open, and leaves the old records as they are. An update to a
version that stores them by name does not carry later changes back: the session may show the ones
from before its update to this version, or none.

Other structural changes are checked again when the coordinator pauses the session for
the transfer. A remote pane whose connection is down stops the update until it is back or
closed (see
[Remote panes after a lost connection](REMOTE_SESSIONS.md#remote-panes-after-a-lost-connection)).

A hidden native bookmark disconnects when asked for update inventory. During
target selection or preparation, a failed client inventory request or poll
triggers a fresh participant check. The coordinator records the departure
and continues only if the same server confirms that the client is gone.
A connected client's failure still stops the update. This exception applies
only to inventory. The saved bookmark number remains available.

## Recover an interrupted update

Run `yinz update --recover --session SESSION` on the server host, with the name that the session had
when the update started. Recovery restores the session if it can, and finishes an update whose new
session has already taken over. It never ends a program to get there.

### When nothing is left to restore

If the session's server has died and no program of the session runs any more, recovery puts the
previous installation back, ends the update as failed and says why. A new update of any kind can
start then. `yinz attach SESSION` resurrects the session from its saved layout, as after any crash.
If the layout is saved under another name, because the server died while it was giving its name to
the new one, recovery moves it back. If it cannot, because that name is in use or has a saved layout
of its own, the message names the one to attach to.

A session with only finished panes is restored with them. If another session has taken its name
meanwhile, or the update stopped before all of their contents were saved, they are given up and the
update ends in the same way.

A session that an earlier recovery has given back to you is never ended by a later one. It goes on
while the update waits for a client that is still missing. Once that session has ended, the next
recovery ends the update too.

### When recovery is refused

A program that still runs, or one whose state is not known, keeps the update open. Recovery is
refused for as long as such a program is there if:

- the server stopped at the very start of the transfer, before the contents of every pane were saved
- the new server crashed while it was taking over a pane

Take the programs over from a different session:

```sh
yinz pty-host list        # shows them as orphaned
yinz pty-host adopt ID    # opens one in the session where you run this
```

For a program on a remote host, add `--host HOST` to both commands, within the 30 minutes that the
host keeps it. Do not run `yinz kill-session SESSION` first: it ends every local program that no
other session has taken over. Once the local programs have ended, run the recovery command again to
end the update. An update with a pane on a remote host stays open, because this host cannot tell
whether its program has ended.

### When another session has the name

A session whose programs still run cannot be restored while another session has its name. Rename the
other one and recover at once:

```sh
yinz --session NAME action rename-session NEW_NAME
yinz update --recover --session NAME
```

Until that recovery has succeeded, do not run `yinz kill-session` on the other session, under either
name. The interrupted programs that no server holds are still labelled with the session's name. They
get the new one when the other session is renamed, and `yinz kill-session` ends every such program
with the session.

### Installations on other hosts

An update does not wait for an installation that its server host cannot reach any more:

- **It was only staged.** Nothing changed there. The next update of that installation discards what
  was staged, and so does `yinz update --recover` there. This also holds for an SSH host that is gone.
- **It has the release, and the update was committed.** The update completes. That installation still
  has to accept it.
- **It has the release, and the update failed.** This happens to a client's machine that was already
  updated when the server host crashed. That installation still has to go back to its old release.

The next update of the session with that client or SSH host attached does what is missing by itself.
To do it sooner, run `yinz update --recover --session SESSION` on the server host. It lists every such
installation with the command to run on its host, also after newer updates of the session:

```sh
yinz --data-dir DATA_DIR update --recover --committed OPERATION      # accept it
yinz --data-dir DATA_DIR update --recover --rolled-back OPERATION    # undo it
```

Copy the command as it is printed. Only the server host knows whether the update was committed, so
do not guess. Accepting an update that failed removes the backup of the old release, and undoing one
that was committed leaves the client on a release that differs from the session's. A plain
`yinz update --recover` on that host therefore changes nothing and says where to look. The server host
does not notice that you have run the command, and goes on listing it until the next update of that
installation. A client's host is identified by the id in `.update-host-id` in its data directory.

An SSH host that is offline when an update finishes does not keep it open either. The temporary
directory of the update can remain there. The outcome names it, and
`yinz update --recover --session SESSION` tries again to remove it.

### Source builds that died with their session

If the session dies during the build, nothing was installed. The next update of a session with that
name, of any kind, first ends the old one. It cannot do that while the build's worker or compiler
still runs. Then no update starts, and the session names the process and the build log. Nothing has
to be cancelled: request the update again once the build has ended.

## Native windows

An interactive native window, a graphical window started by the `yinz` CLI,
takes part in source updates, whether local or opened with `yinz terminal --remote
HOST` (#260, see [Remote windows](native-terminal.md#remote-windows)). Embedded
windows, including forwards an embedder owns, `--record` and `--duration-secs`
openings, and `--headless` attachments do not take part in in-place updates (see
[Release updates](native-terminal.md#release-updates)). The
window advertises source-update support with its native participation. It
receives the artifact through its own installation's participant helper, so a
window from a separate installation gets its own copy, prepared and published
there. The native restart then replaces the window in place (see
[Native restart](native-terminal.md#native-restart)): the window execs its
published installation, and its successor attaches with the original client's
identity. At readiness the successor, like every other client,
must attest that it runs the pinned executable's digest.

Prerequisites: the window runs on Linux x86_64 or aarch64, like every participant.
Its running build and the pinned source must both include native source-update
support (#259).

Each refusal below happens before any installation is published:

- A native window from an older build participates in release updates but does
  not advertise source updates. If it is attached when the operation starts, the
  operation stops before the build with
  `client N must be upgraded before a source update`. A window that attaches during
  the build is refused before preparation with
  `client N does not support source updates; no installation was published`.
  Close that window, or reopen it from a current build, and retry.
- A `--remote HOST` window from a build before #260 does not take part at all: its
  opening advertises neither native participation nor source updates. It is refused
  with the same messages as an older window, before the build or before preparation.
  Close it, or reopen it from a current build with `yinz terminal --remote HOST --
  SESSION`, and retry.
- A pinned source older than native source-update support cannot restart a native
  window, because its successor could not attest its source identity. Before
  publication, the coordinator reads the staged executable's capabilities and stops
  with `the pinned source cannot restart native window client N: it predates native
  source updates; no installation was published`. Close the native windows, or
  update from a source that includes the support.
- A remote native window needs a staged image with remote native resume (#260).
  An older one is refused before publication, on every channel, with `the staged
  release cannot restart remote native window client N: it predates remote native
  updates; no installation was published. Close or detach that remote window, or update
  to a release or source that includes remote native updates, then retry`. A source
  that includes remote native updates is one from #260 onwards.
- A session that was renamed while its update was staged needs a staged image that
  restarts native windows under the new name. A pinned source from before that support
  is refused with `the staged release cannot restart native window client N in a session
  that was renamed while its update was staged; no installation was published. Start the
  update again`. The new update starts under the current name, so it is not refused.
- An embedded, `--record`, `--duration-secs` or `--headless` window never
  advertises source updates, by design. It is refused with the same
  messages as an older window: before the build if it is attached when the
  operation starts, before preparation if it attaches during the build. Reopening
  it does not help. Detach that window, run the update from a local native window
  or an ANSI `yinz attach`, and retry.
- An older or non-participating native window that attaches after preparation
  begins is disconnected, as any unsupported late client is.

The real-desktop acceptance (`restart_desktop.rs`, source update case) runs on local
x86_64 only. The Docker SSH acceptance (`sequential_update_ssh.rs`, `native_window`)
restarts a remote window surface-free against a same-architecture SSH host on the stable
and prerelease channels only; its source-channel case needs a desktop and is tracked as
Agenda yinz #439. aarch64
and mixed-architecture native windows, including a remote window whose host differs in
architecture from the server's, are not validated.

Use **Yinz update status** for operation progress. Journals and build records live
under `<data-dir>/updates/<operation>/`; the source build log is
`source/build.log`. Retrying an interrupted operation retains its original mode,
commit, and artifacts. An uncertain pane launch is not automatically repeated.
Keep journals and artifacts while recovery is pending. After successful commitment,
the server removes its operation-owned source checkout and staged archives while
retaining the build record and log.

During the transfer, `snapshot.json` in the same directory holds the contents of every
terminal, scrollback included. It is kept only while the update is unfinished, because
recovery needs it, and is removed when the update completes or has been rolled back. If it
cannot be removed, the update's outcome stays the same and the log says so. The next update
of any session with the same data directory removes what earlier finished updates left
behind, including those of older versions. `journal.json` stays.

A new server can start only from a coherent executable and builtin generation
while an update claim is active. If startup reports a missing journal for the
active claim, ask the installation owner to inspect both reported paths before
retrying. Recovery exits unsuccessfully in this case. For an interrupted exchange
with its journal in place, use the executable identified as the claim's owner
and the original data directory:

```sh
'/path/to/installed/yinz' --data-dir '/path/to/original/data' update --recover
```

Follow the [installation and session recovery instructions](../README.md#publishing-a-release).
Keep the update records for the installation owner to inspect if startup reports
that they are malformed or unreadable.

Source updates currently support Linux only. Cross-compilation and artifact-header
validation do not establish execution on a different CPU; physical aarch64 and
mixed-architecture validation must be reported separately from local x86_64 tests.
