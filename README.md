# Yinz

Yinz is a terminal multiplexer for coding agents, forked from Zellij.
Detach without stopping your agents, editors or shells. Reconnect from
a terminal or native window. [Manage agents in a browser](docs/features/web.md).

## Quick start

[Install Yinz](#install). In a project directory, run `yinz attach --create work`.

| Task | Default shortcut |
| --- | --- |
| Open the command palette | `Ctrl+Alt+p` or `Ctrl+o`, `l` |
| Split right | `Ctrl+p`, `r` |
| [Start an agent](docs/features/agents.md#start-a-conversation) | `Ctrl+e`, `n` |
| Find an agent waiting for input | `Ctrl+e`, `a`, `Tab` |
| Read its conversation or focus its pane | `Enter` or `Ctrl+Enter` in the list |
| Detach | `Ctrl+o`, `d` |

Reconnect with `yinz attach work` or `yinz terminal work`.
For Codex activity reports, run `yinz hooks install --agent codex` on the
agent host. To teach Codex to use Yinz, run `yinz skills install --agent codex`.

[Take the tour](docs/features/README.md) · [Configure Yinz](docs/features/configuration.md) · [Use SSH](docs/features/remote.md) · [Connect a phone](docs/features/web.md#connect-a-phone) · [Automate tasks](docs/features/automation.md)

## Install

Download your archive and `SHA256SUMS` from
[GitHub Releases](https://github.com/zacharyhamm/yinz/releases).
Each archive lists runtime libraries in `DEPENDENCIES.txt`.

| Platform | Archive |
| --- | --- |
| Ubuntu 24.04 or compatible glibc, x86_64 | `yinz-x86_64-unknown-linux-gnu.tar.gz` |
| Ubuntu 24.04 or compatible glibc, ARM64 | `yinz-aarch64-unknown-linux-gnu.tar.gz` |
| macOS 15+, Apple Silicon (unsigned) | `yinz-aarch64-apple-darwin.tar.gz` |

Verify the download. On macOS replace `sha256sum` with `shasum -a 256`.

```sh
sha256sum --ignore-missing -c SHA256SUMS
```

Once **your archive** reports `OK`, extract it and run the installer.
For Linux x86_64, use

```sh
tar -xzf yinz-x86_64-unknown-linux-gnu.tar.gz
./install.sh
```

Add `$HOME/.local/bin` to `PATH`. The installer puts `yinz` there and the
web frontend in the Yinz data directory. For custom paths, run
`./install.sh --bin-dir BIN --data-dir DATA`. Pass `--data-dir DATA`
to Yinz thereafter, including during updates.

### From source

Install stable Rust, `protoc`, a C/C++ toolchain, Make, CMake and Perl.
Linux builds also use `pkg-config`, zlib development files and the
`mold` linker. Leave `OPENSSL_NO_VENDOR` unset for bundled OpenSSL.

```sh
mkdir -p "$HOME/.local/bin"
cargo x install "$HOME/.local/bin/yinz"
```

Use `--low-memory` on smaller machines or `--data-dir PATH` for custom data.
Reinstalling replaces shipped web files, including local edits. For development,
`cargo x run --quick-run` installs assets under `target/dev-data`.

## Updates

`yinz update` updates the installation. Existing sessions keep their version.
To [update a running session](docs/features/sessions.md#update-while-programs-run),
choose **Update Yinz…** in the Sessions palette. If interrupted,
[recover the update](docs/SOURCE_UPDATES.md#recover-an-interrupted-update)
before killing a session.

## Plugins and development

List builtins with `yinz plugins list`. Run `yinz plugins docs` for offline help.

- [Rust clock example](docs/PLUGINS.md#rust-clock) · [Runners](docs/PLUGIN_RUNNERS.md#configured-runner-example) · [Git plugins](docs/GIT_PLUGINS.md) · [Testing](docs/PLUGIN_TESTING.md)
- [Port Scheme plugins](docs/PLUGIN_SDK.md#porting-scheme-plugins) · [Remove old OpenCode hooks](docs/AGENT_CLI.md#cleaning-up-an-older-opencode-installation)
- For development, install `cargo-nextest` and Node.js 20 or newer. The
  [local merge gate](docs/CI_REGRESSIONS.md#local-checks) also needs Python
  3.12 as `python3` and `python3.12`, and Deno 2.9 or newer. The legacy
  bootstrap tests require Git 2.43.0 on Linux x86_64. See `cargo x --help`
  and the [issue lifecycle](docs/ISSUE_LIFECYCLE.md).

## Publishing a release

Run CI locally. Commit matching versions in `Cargo.toml` and `Cargo.lock`,
then push an annotated `v<version>` tag. GitHub Actions builds and publishes
archives, checksums and release notes. Prerelease tags publish prereleases.
Reruns finish drafts and leave published releases intact.

To release local `main` without GitHub's runners, run CI locally. Then run this
on Linux x86_64 with an Apple silicon Mac reachable over SSH (`cube` by default):

```sh
swamp workflow run yinz-release --input channel=alpha   # or stable
```

It infers the next version from `Cargo.toml`. After v0.1.7, `alpha` releases
v0.1.8-alpha.0 and `stable` releases v0.1.8. To start another series, commit an
untagged version such as 0.2.0 first. Once every archive passes its checks,
the workflow pushes `main`, a `Prepare v<version>` commit and its tag together,
cancels the Actions run that the tag starts, and publishes. Failed builds push nothing.
It waits for a running lifecycle merge. Later merges wait until the tag is pushed.

This needs Swamp, Podman and an authenticated `gh`. The Mac needs `rustup`,
Python 3.12+, `protoc` and CMake. Use `--input macHost=HOST` for another Mac.
Add `--input publish=false` to only build and check the archives, which stay in
`~/.cache/yinz-release`. After a failure, `swamp workflow resume yinz-release --run <id>`
retries the failed steps. If `main` moved in the meantime, start a new run.
