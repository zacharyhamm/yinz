yinz is not zellij

A terminal multiplexer for managing agents. Started as a zellij plugin, but
zellij plugins couldn't do what I wanted, so I forked zellij. Many agent turns
later, we have yinz.

Hit "Ctrl+o+l" to launch the command palette. Or Ctrl+alt+p. Projects register
automatically when you launch an agent in a git repository. A project is defined
by the git remote, or if that is not set, just the path. In the palette,
**Create new project…** makes a folder and Git repository. **Adopt existing
project…** remembers an existing folder without changing its files. Both let
you [open an agent or terminal](docs/agentic-development.md#projects-in-the-command-palette)
in the project.

Yinz automatically rethemes agents launched via "Spawn". Type "theme" in the
command palette to choose a theme.

Type "config" in the command palette to change any setting while Yinz runs, for
this session or permanently. One you might want to set: "Agent width (columns)"
(max_agent_width), which keeps agents readable on wide screens.

Press `Ctrl+e`, then `a` to [browse running agents](docs/agentic-development.md#agents-in-the-command-palette).
`Tab` jumps to the next agent waiting for input. Press `Enter` to inspect it
or `Ctrl+Enter` to focus its pane.

Yinz works best with a modern terminal emulator. I use kitty and ghostty. Yinz
makes use of the kitty graphics protocol. Applications in shared panes see one
session color baseline, whichever client is attached:
[Terminal colors in shared panes](docs/TERMINAL_COLORS.md).

Yinz is pretty fast! It runs `notcurses-demo` pretty well, which causes upstream
zellij to panic.

Build plugins with the [Rust SDK](docs/PLUGIN_SDK.md) or a protocol v1 runner.
To [load a plugin from a local or remote Git repository](docs/GIT_PLUGINS.md),
set its entrypoint to the relative path of its `plugin.kdl` manifest.

Yinz has good remote support. Use something like tailscale to make your remote
server accessible over the internet. Build yinz on the remote (we have no
automation for this right now), and on the client. Then from the client type:

`yinz attach --remote $HOSTNAME`

yinz will forward its unix socket over SSH back to the client. It will
automatically reconnect if the SSH connection is dropped. Feel free to close
your laptop and let it sleep. When you open it back up, yinz will reconnect to
your remote session automatically.

Yinz is mostly developed on Linux, although the client is tested on macOS a bit.

This is a personal project: it does what I want it to for my work. But it has
extensive plugin hooks, and can be heavily customized.

It surely has bugs. When I run into an issue, I tend to fix it on the spot. It
is pretty stable though, I haven't run into a panic in a long time.

Yinz works best with agents if you install the skills and hooks:

`yinz hooks install`

`yinz skills install`

### Web app

Yinz can serve a web app for watching and answering your agents from a phone or
desktop browser. It is off by default. Set a password, then enable the listener
in `config.kdl` and start a new session:

```sh
yinz set-password
```

```kdl
web {
    enabled true
}
```

Open `http://127.0.0.1:7419/` and sign in with the password. "Remember this
device" keeps the sign-in after the browser closes. The page lists the agents in
every local session under **Needs you**, **Working** and **Idle**. Opening an
agent shows its timeline, its current screen and run details. From there you can
send a prompt, send keys such as `1`, `Enter` or `Esc`, or focus the agent on the
desktop. In the command bar at 1100 CSS pixels and wider, choose **Log out** to
sign out this device, or choose **Log out all** and confirm with **Yes** next to
**Revoke all?**. At narrower widths, open **Menu** for **Log out** or
**Log out everywhere**, which asks for confirmation.

The listener binds to loopback. For access from a phone, expose it to your
tailnet with Tailscale Serve, never Funnel. Setup, security policy, the builtin
app's behavior and `yinz web status` are documented in [WEB.md](docs/WEB.md).

## Unreleased changes

Yinz now runs all 22 builtins through Rust SDK factories compiled into the
binary. Use `yinz plugins list` to see their `yinz:` locations.

| Pane policy | Builtin tags |
| --- | --- |
| Always | `agent-exit`, `configuration`, `multiple-select`, `quit-confirmation`, `shared-test`, `strider`, `compact-bar`, `tab-bar`, `status-bar` |
| Unless `duplicate_focused="true"` | `new-agent` |
| Headless | `context-menu`, `agent-policy`, `layout-palette`, `plugin-palette`, `link`, `file-finder`, `agent-service`, `project-store`, `session-palette`, `configuration-palette`, `web`, `host-command` |

Rebuild Yinz to change builtin code. The web frontend still needs the
[separately installed static files](#install). External plugins run as
protocol v1 processes selected by a manifest.

## Migrating from Steel

Yinz no longer includes the Steel engine, `yinz:repl`, or the local or remote
`yinz repl` command. For `yinz:agent-opencode` and old provider hooks, follow
[OpenCode cleanup](docs/AGENT_CLI.md#cleaning-up-an-older-opencode-installation).

External Scheme plugins and the Steel SDK have been retired. Yinz leaves
`.scm`, `.ss` and `.sld` files in place and ignores them during discovery.
An explicit script reference fails even if a manifest has the same name.
Back up your plugins and configuration on each host before editing.
Remove or rename the reserved `steel` key in `plugin_runners` first.
Then update affected manifests to use `runner "exec"` with a v1 executable
or a [trusted configured runner](docs/PLUGIN_RUNNERS.md#configured-runner-example).
Renaming a runner alone cannot convert Scheme code. See the
[SDK migration table](docs/PLUGIN_SDK.md#porting-scheme-plugins) and
[Rust clock](docs/PLUGINS.md#rust-clock) for a working example.

Port the plugin to the Rust SDK or a public v1 runner. Declare its command,
pane, workers, permissions and any agent provider JSON in `plugin.kdl`.
Use native tools to edit, format and test the code. Run
`yinz plugins check ./panel/plugin.kdl` before loading it.
Update aliases, background loads, hooks, keybindings, layouts, saved session
inputs and remote launch commands on each host. Git aliases need an explicit
`entrypoint="plugin.kdl"` or a relative path such as `src/plugin.kdl`.
For web customization, set the builtin web alias title or configure
`web { plugin "…" }` with a manifest that publishes the site.

## Install

Download the archive for your platform and `SHA256SUMS` from
[GitHub Releases](https://github.com/zacharyhamm/yinz/releases). Linux builds
target x86_64 or ARM64 on Ubuntu 24.04 and compatible newer glibc systems; macOS
builds target Apple Silicon on macOS 15 or newer. Linux runtime libraries
include glibc, libgcc, libstdc++, and zlib; each archive includes
`DEPENDENCIES.txt` with its exact linked libraries. macOS releases are not
signed or notarized.

For example, on Linux x86_64, from the directory containing both downloads:

```sh
sha256sum --ignore-missing -c SHA256SUMS
tar -xzf yinz-x86_64-unknown-linux-gnu.tar.gz
./install.sh
```

On macOS use `shasum -a 256 --ignore-missing -c SHA256SUMS` and the
`yinz-aarch64-apple-darwin.tar.gz` archive. Confirm the downloaded archive
reports `OK` before extracting it. The installer defaults to
`$HOME/.local/bin/yinz`; ensure `$HOME/.local/bin` is on your `PATH`. Builtins
go to `${XDG_DATA_HOME:-$HOME/.local/share}/yinz` on Linux (XDG_DATA_HOME must
be absolute) or `$HOME/Library/Application Support/org.Yinz-Contributors.Yinz`
on macOS.

Override destinations with
`./install.sh --bin-dir /path/to/bin --data-dir /path/to/data`. When using a
custom data directory, launch with `yinz --data-dir /path/to/data`. Install the
entire archive: copying only the binary, including via cargo-binstall, does not
install the web frontend.

For a source build, install stable Rust and `protoc`. For development tests,
install `cargo-nextest` and see the [plugin test guide](docs/PLUGIN_TESTING.md).
Build and install from this checkout with the following command.

```sh
cargo x install "$HOME/.local/bin/yinz"
```

This builds a release binary with 22 Rust SDK builtins and installs web assets into the default
Yinz data directory, under `plugins/builtins/web/static/`. Choose another binary
destination by changing the path. To select a data directory, use:

```sh
cargo x install "$HOME/.local/bin/yinz" --data-dir /path/to/data
yinz --data-dir /path/to/data
```

Release builds use ThinLTO with 8 codegen units. On machines with less memory,
use `--low-memory` to increase the count to 16:

```sh
cargo x install "$HOME/.local/bin/yinz" --low-memory
```

Reinstalling replaces shipped web assets, including local edits. It preserves
unrelated files and user plugins. The web assets are installed before the binary.
Copying only the binary does not produce a complete installation. There is no
embedded fallback or automatic runtime installation.

For development, `cargo x run` installs web assets into its selected data
directory. Use `cargo x run --quick-run` for `target/dev-data`. `cargo x build`
does not install web assets.

The shared HTTP dependency bundles OpenSSL, including in individual-crate builds,
so host OpenSSL upgrades do not break compilation. Building bundled OpenSSL needs
a C compiler, Perl and Make. Leave `OPENSSL_NO_VENDOR` and its target-prefixed
equivalents unset unless deliberately using a compatible system OpenSSL.

The [local issue lifecycle](docs/ISSUE_LIFECYCLE.md) uses Agenda descriptions,
Swamp workflows and visible Yinz agent panes to develop, verify and merge locally.
It also documents the reusable `@yinz/agent` Swamp extension.

## Publishing a release

After merging the release workflow, update the workspace version in `Cargo.toml`
and the corresponding lockfile entries, then commit those changes. Tag that
commit with the matching version and push the tag:

```sh
git tag -a v0.1.0 -m "Yinz v0.1.0"
git push origin v0.1.0
```

The release workflow builds all three native archives, checks installation and
executable versions, and publishes them with SHA-256 checksums and generated
notes. Tags such as `v0.2.0-rc.1` publish prereleases and must also match the
workspace version. No personal token is required; GitHub Actions must be enabled
for the repository. Only the publishing job receives repository write
permission.

A failed upload leaves a draft; rerun the workflow to replace its assets and
finish publishing. Already published releases are never overwritten. Release
builds do not run the full workspace or integration test suites.

Update an existing installation to the latest stable release with `yinz update`.
This verifies the release checksum, updates bundled web assets, and replaces
the executable you invoked (resolving symlinks). Equal or newer versions are left
unchanged. For a custom data directory, use `yinz --data-dir /path/to/data update`.
The installation directories must be writable by your account. Existing sessions
keep running; restart them to use the new binary.

Updates recover an interrupted installation before trying again. To recover from
an installation journal without fetching another release, run `yinz update --recover`,
using the original `--data-dir` if customized. When it finds a journal, the command
names the installation update. If it was already committed or rolled back, the
command reports whether it removed staging directories or released the installation claim.

A new server refuses to start while an active claim describes a split or
unverifiable executable and builtin installation. If startup identifies a
missing journal for an active claim, ask the installation owner to inspect the
reported claim and journal paths before retrying. Recovery exits unsuccessfully
in this case. For an interrupted exchange with its journal in place, use the
executable that owns the claim and the original data directory:

```sh
'/path/to/installed/yinz' --data-dir '/path/to/original/data' update --recover
```

If the claim or journal is unreadable or malformed, ask the installation owner to
check the records and permissions before retrying. Existing servers keep using
their pinned executable and builtin generation during recovery.

A pending session update can have a different operation ID or have no installation
journal yet. If a participant reports that it is busy, wait for preparation to
finish. From a shell on the server host, run `yinz update --recover --session SESSION`
with the original session name. For a custom data directory, run
`yinz --data-dir /path/to/data update --recover --session SESSION`. If the server
was started with `YINZ_SOCKET_DIR`, set it to the same value in the recovery shell.
The command uses the session’s recorded operation and release channel, even while
input is paused.

A session stays usable while its update checks, downloads and stages every
installation. Input pauses only while terminals move to the new server; anything typed
then is discarded, and the session says so. If the update process dies before that move,
the session takes input again and names the recovery command.

You can rename or quit the session and detach clients in the meantime. Recovery keeps
using the name that the session had when the update started. Once the terminals have
moved, the new name works too. If you quit the session,
the update ends and nothing is installed. A client with its own installation that
detaches before the transfer keeps its old release, and the update continues without it.
A client that no longer answers, for example because its machine is asleep, is detached
after a short wait, and the update continues without it in the same way. Attach it again
when it is back. The files staged for a client that was left out are discarded by the
next update on its host, or by `yinz update --recover` there. If that client is Yinz
0.1.2 or older, it cannot discard them itself: attach it to a session on the same server
host and update that session.

Failures before session handoff restore the previous installation, even if the new
server crashed. A local pane whose supervisor process died during the transfer returns as
an exited pane with its last screen and its command, and the other panes keep running. If a
supervisor or a remote host is only unreachable, the session stays paused; run the recovery
command above once it is back, within 30 minutes for a remote host. Recovery is refused
after that. It is also refused while a program still runs if the new server crashed while it was
taking over a pane, or the old one stopped at the very start of the move. Those programs can be
taken over from another session with `yinz pty-host list` and `yinz pty-host adopt ID`. Do that
first, because `yinz kill-session` ends them.

If the session's server has died and none of its programs runs any more, recovery restores the
previous installation and ends the update as failed. `yinz attach SESSION` then resurrects the
session from its saved layout, and a new update can start. Finished panes are not restored if
another session has taken the name. If programs still run and another session has the name, rename
that session with `yinz --session NAME action rename-session NEW_NAME` and recover at once. Until
recovery has succeeded, do not run `yinz kill-session` on it under either name: it would end the
interrupted programs too.

After handoff, recovery finishes the committed update to preserve work entered in the new session,
even if the new session has ended since. The saved terminal contents are deleted once the update
completes or is rolled back.

An installation on another host that cannot be reached does not keep an update open. If it was only
staged, its next update or `yinz update --recover` there discards that. If it already has the
release, its next update in the session accepts or undoes it. To do that sooner, run
`yinz update --recover --session SESSION` on the server host. It prints the command for each such
installation, with `--committed OPERATION` or `--rolled-back OPERATION`. Run it on that host as
printed, and do not guess which of the two is right. See
[the update guide](docs/SOURCE_UPDATES.md#recover-an-interrupted-update).

Use `yinz update --prerelease` to select the highest published semantic version,
including prereleases and stable releases. The Sessions palette offers
**Update Yinz including prereleases…** for a coordinated update of the running
session. The existing **Update Yinz…** action remains stable-only. Opt-in applies
to that request; it does not change a persistent installation channel. Interrupted
session updates keep their original channel and pinned release when retried.

Install a build containing this option before using it. Older live-session
participants that cannot prepare prereleases must be updated manually first.
Native terminal windows of the session restart in place under both actions; see
[Release updates](docs/native-terminal.md#release-updates) for which windows take part.
Checksums, executable-version checks, compatibility checks, rollback, and downgrade
protection apply to prereleases too. Local-source updates are unchanged.
