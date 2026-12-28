# Project Bubblewrap environments

On Linux, install `bwrap` 0.10.0 or newer and enable user namespaces.
A primary Git checkout and its contained worktrees share one private home.

**Review setup commands and mounts first.** The agent can write the
whole checkout, including `.git` and other worktrees. It can read exposed
files, use the network and control Yinz on the host.

## Declare the environment

Create `.yinz/bubblewrap.kdl` in the primary checkout. Even from a linked
worktree, Yinz reads the primary checkout's file. For a host override,
put a `project` block in your Yinz configuration directory's `bubblewrap.kdl`.

```kdl
project "/absolute/path/to/repository" {
    path "${SANDBOX_HOME}/.local/bin"
    check "git" "--version"
}
```

The matching block replaces the project file. Yinz skips missing roots
and rejects duplicate canonical paths. Select a different directory with
`yinz --config-dir PATH bubblewrap prepare`.

Both locations accept the same declarations.

| Declaration | Effect |
| --- | --- |
| `ro-bind "source" "destination"` | Mount a host file or directory read-only. |
| `path "directory"` | Append one absolute directory to `PATH`. |
| `env "NAME" "value"` | Set a variable. |
| `inherit-env "NAME"` | Require the variable from the preparing or launching process. |
| `seed "source" "destination"` | Copy a file into the private home with mode `0600` on every preparation. |
| `setup "program" "arg" ...` | Provision the home during preparation. |
| `check "program" "arg" ...` | Test requirements after setup and before launch. |

Sources may be relative to the primary checkout. Destinations must be
absolute. Seeds must land inside `${SANDBOX_HOME}`. Avoid overlapping
destinations and system, runtime, home or repository mounts.

Yinz expands only `${HOST_HOME}` (host home at preparation), `${REPOSITORY}`
(primary checkout) and `${SANDBOX_HOME}` (`/home/yinz`). Use `sh -c` for
shell syntax. Yinz reserves `HOME`, `PATH`, `TMPDIR`, `YINZ_*`,
`CARGO_TARGET_DIR` and the XDG runtime, config, cache and data directories.

## Prepare and launch

This example requires a committed `main` branch and [Codex and its hooks](#rust-and-codex-example)
inside the sandbox. **`--allow-yinz` lets Codex tools reach Yinz and the
internet** in workspace-write mode.

```sh
yinz bubblewrap prepare
yinz agent spawn --kind codex --branch my-change --bubblewrap --allow-yinz
```

Use `yinz bubblewrap prepare --project PATH` for another checkout. Preparation copies
seeds, runs setup in order and checks the result. **Repeat after edits.**
Stop agents first to release the lock. Setup must tolerate reruns. Failed
preparation preserves the home and logs but disables launch until success.

Launch uses the saved declaration, repeats checks and verifies the program
on the sandbox `PATH`. Each check suite has ten seconds. Inspect `prepare.log`
and `launch.log` under `<data-dir>/bubblewrap/environments/<repository-hash>/`.
Private homes live under `bubblewrap/homes/`.

For [JSON launches](AGENT_CLI.md#launch-files) set `"bubblewrap": true`.
SSH, external worktrees and Git metadata outside the primary checkout are
unsupported. A failed launch never falls back to the host.

## Rust and Codex example

Install `curl`, Git, a C compiler and required development packages on
the host. Adjust the Codex mount for your executable. A wrapper may need
additional mounts.

```kdl
path "${SANDBOX_HOME}/.cargo/bin"
path "${SANDBOX_HOME}/.local/bin"
env "CARGO_HOME" "${SANDBOX_HOME}/.cargo"
env "RUSTUP_HOME" "${SANDBOX_HOME}/.rustup"

ro-bind "${HOST_HOME}/.local/bin/codex" "/opt/codex"
// Use a private launcher so the recognized executable name remains codex.
setup "sh" "-c" "mkdir -p $HOME/.local/bin; ln -sf /opt/codex $HOME/.local/bin/codex"

setup "sh" "-c" "if [ ! -x $HOME/.cargo/bin/rustup ]; then curl --fail --show-error --location https://sh.rustup.rs -o /tmp/rustup-init.sh && sh /tmp/rustup-init.sh -y --no-modify-path; fi"
setup "rustup" "toolchain" "install" "stable"
setup "yinz" "hooks" "install" "--agent" "codex"
check "cargo" "--version"
check "codex" "--version"

// Optional. Uncomment to copy login credentials on every preparation.
// seed "${HOST_HOME}/.codex/auth.json" "${SANDBOX_HOME}/.codex/auth.json"
```

Keep credentials out of KDL and command arguments. Literal `env` values
persist in the saved declaration. The agent, owner and root can read
inherited values. Repeating `seed` overwrites private copies.

## What the agent can access

- Each launch gets private temporary and runtime directories, devices and
  process namespace. System tools, libraries, DNS settings and certificates
  mount read-only.
- `YINZ_SOCKET_DIR=/run/yinz-control` exposes local Yinz sockets. The
  read-only mount permits commands to other sessions. Commands and reports
  follow pane transfers. Relaunch if the host replaces the control directory.
- Managed Codex uses a private app-server until the pane closes.

Restart, rerun, fork, duplicate and archive resume preserve the sandbox.
Layouts use `bubblewrap="/path/to/repository"` on a command pane.
The [agent picker](features/agents.md#launch-an-agent) can ask to launch
on the host for a different project.
