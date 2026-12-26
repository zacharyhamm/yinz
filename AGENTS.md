# Yinz

Rust Cargo workspace with a client/server split over IPC and manifest plugins
using protocol v1. Configuration uses KDL.

## Build and test

Use `cargo x` (`cargo xtask`). See `cargo x --help` for all commands.
The toolchain is `stable`, with no MSRV policy. Install `protoc` and `cargo-nextest`. Git plugin tests run `git daemon` (Fedora: the `git-daemon` package).
The Linux source-update fixture also uses `strip` from binutils to package the
executable with release-like symbol removal.

```sh
cargo x build                 # native binary (does not install builtin files)
cargo x test                  # workspace unit tests and doctests
cargo x integration-test -j 16 # whole-app tests
cargo x lint                  # deny warnings; --fix applies suggestions
cargo x format                # --check verifies without rewriting
cargo x ci check              # format --check, lint, test, integration-test
cargo x run -- -l strider
cargo x bench                 # render throughput; separate from the gate
```

**Local merges require rebasing onto current local `main`, then running
`cargo x ci check` on the rebased commit before fast-forwarding `main`.** Skip
the full check only when the user explicitly requests it for that merge, and
record the request. The issue lifecycle holds a repository-wide merge lock
across rebase, checks and merge; see [the lifecycle guide](docs/ISSUE_LIFECYCLE.md).

Outside a merge, run full test suites only when the user explicitly requests
them. This includes unfiltered workspace tests and integration suites. Handing
off a branch or opening a PR alone does not authorize a full-suite run. Select
tests for the changed behavior and affected callers during development. This
test-selection policy also applies when local instructions recommend full suites.

When requested, `cargo x ci check` runs every phase even after failures and uses
16 integration-test workers. These suites run separately, and `cargo x ci check`
does not run them:

| Command | Requirement |
|---|---|
| `cargo x remote-test` | Docker with a real SSH server |
| `cargo x test -- -p yinz --test native_terminal --run-ignored only -j 4 -E 'test(/native_clipboard_publisher_/)' --no-tests fail` | Linux with `sway`, `Xwayland` and `wl-clipboard`; starts private headless desktops |
| `cargo x test -- -p yinz --run-ignored only -j 2 -E 'binary(yinz) & test(/^live_update::tests::client_update_real::restart_desktop::/)' --no-tests fail` | Linux with `sway`, `Xwayland` and `wl-clipboard`; real-process native restarts with the clipboard publisher lease on private headless desktops |
| `env PLAYWRIGHT_BROWSERS_PATH=$PWD/target/web-browser cargo x integration-test --run-ignored only -E 'test(web_builtin_browser_phone_flows)' -j 16` | Node 20 or newer, the test-only Playwright package and its Firefox in this worktree; see [PLUGIN_TESTING.md](docs/PLUGIN_TESTING.md#builtin-web-app) |
| `cargo x test -- -p yinz-tunnel --run-ignored only -E 'test(real_five_minute_cut_resumes_within_two_seconds) + test(lossy_profile_recovery_times)' --no-tests fail --no-capture` | None. Takes about six minutes: a real five-minute outage, then the recovery times on lossy links |

For the remote suite, run `--build` before `--test`.

Remote SSH and the older E2E suite build GNU release binaries in
Debian 13 slim through Docker. The builder matches the host architecture
(x86_64 or ARM64). Cargo caches stay under
`target/linux-build/`. Remote SSH also accepts `--build --native` on Linux for
a debug build if the host binary runs with Debian 13's libraries.

For the older E2E suite, run `cargo x ci e2e --build`, then
`docker compose up -d --build`, then `cargo x ci e2e --test tests::e2e::`.
The filter selects the five terminal tests.
The SSH fixture listens on localhost port 2222 with user/password `test`/`test`.

**Never set `CARGO_TARGET_DIR` or change `build.target-dir`.**
**In a worktree, NEVER use a shared `target/`. Isolate your builds and tests.**
Keep a separate, real `target/` directory in each worktree; do not symlink it to
another checkout or hardlink mutable build artifacts. Do not copy workspace
binaries or build metadata between worktrees. Concurrent builds can replace a
binary while tests run, causing tests to execute another checkout's code.
Build the worktree's own binary before testing.

`cargo x install <destination>` defaults to `release`. `--profile dev` leaves
the host unoptimized. Both release profiles use ThinLTO. `release` uses 8 codegen
units and `--low-memory` selects `release-low-mem` with 16. Web assets from
`yinz-builtins/assets/plugins/web/static/` must be installed in `<data-dir>/plugins/builtins/web/static/`.
`cargo x install <destination> --data-dir <directory>` installs them before the binary.
Without `--data-dir`, installation uses Yinz's default data directory. Reinstalling
replaces shipped files, including local edits, and preserves unrelated files.
`cargo x run` provisions its selected directory (`target/dev-data` with `--quick-run`).
Copying only the binary does not produce a complete installation.

### Arguments and test selection

Put xtask flags first. Remaining arguments go to:

| Command | Forwards to |
|---|---|
| `x test`, `x integration-test` | `cargo nextest run` |
| `x build`, `x install` | Native `cargo build` |
| `x run` | Yinz |
| `x bench` | Criterion |
| `x ci e2e` | E2E runner |

Select tests for the changed crates and affected behavior:

```sh
cargo x test -p yinz-server
cargo x test some_test_name
cargo x test -p yinz-screen -E 'test(/^screen::screen_tests::tabs::/)'
cargo x integration-test -E 'test(resize)' -j 16
```

Use nextest's `--no-capture` and `-j N`, not libtest's `--nocapture` or
`--test-threads`. Package selection also narrows doctests. A name or filterset
skips doctests because `cargo test --doc` cannot express that selection.
To list tests, including ignored ones, use
`cargo nextest list --workspace --all-features --run-ignored all`.
Doctests are not listable.

Remote tests accept `--test -- --exact <name>`.

For a bare `cargo test` inner loop, run from the repo root without `--target`.
Nextest runs each test in a separate process; bare `cargo test` does not.

For shared libraries, plugin APIs, rendering, dependencies, tooling, or changes
across multiple crates, consider downstream behavior when selecting tests.
These changes do not automatically require or authorize a full-suite run.

In-process whole-app tests use a fake OS backend. The real `yinz-server-os/`
backend runs end to end only in tests that spawn the `yinz` binary, mainly the
root package's tests and the integration suite's plugin-test sessions. A few
`yinz-server` attachment tests also drive its socket writer in process, the only
dev-only exception in `ROOT_ONLY_DEV_EXCEPTIONS` (`xtask/src/metadata.rs`). For
`yinz-server-os/` changes, select relevant tests from `yinz-server-os`,
`yinz-server`, the root package, and the integration suite. Include relevant
remote tests when remote spawning changes.

For selected tests that bind TCP or Unix sockets, use sandbox escalation on the
first attempt.

### Failures and test timing

- Use `-j 16` for integration tests. Reduce to `-j 4` on smaller or busy machines.
  Check for competing runs in other worktrees before starting.
- Fix issues discovered during work in the current branch and worktree, as part
  of the same stream of work. Do not move them to separate branches or worktrees
  unless the user requests it.
- Treat every test flake or timeout as a defect. Record the failure, investigate
  its cause, and fix it in the current change. Diagnostic reruns help identify
  the cause. A passing rerun does not resolve the failure.
- Use `yinz-test-support`'s `Watched<T>::wait_until(what, timeout, predicate)`
  instead of sleeps. Screen and plugin instruction logs already use it.
- Wait for render **content**, not `snapshots.last()` or a render count. See
  `wait_for_settled_render` in `yinz-screen/src/unit/screen_tests/mod.rs`.
  Count renders only when the test controls a batch with a fixed count, and
  explain why scheduling cannot change it in a comment.
- Create small fixtures that sync many files (databases, update journals) in
  `yinz_test_support::synced_fixture_parent()`. It is in memory where the host allows it.
  On a busy disk, 150 syncs in sequence can outlast the 60-second limit.
- Use `yinz_test_support::write_warm_script` for executable stubs. The first
  execution can take seconds on macOS. Give tests ample time unless timing is
  the behavior under test. Do not convert existing sleeps in bulk.

### Platform constraints

- On macOS, child waiters must poll `waitpid` with `WNOHANG` for continued
  children; blocking waits and `SIGCHLD` do not report them.
- A full Unix socket backlog returns `ECONNREFUSED` on BSD, `EAGAIN` on Linux.
  Retry for `IPC_CONNECT_TIMEOUT` before treating a BSD socket as stale.
- Canonicalize paths before comparing them: macOS aliases `/tmp` and `/var`.
  Use `/usr/bin/true`, which exists on both macOS and Linux.

## Layout

| Path | Purpose |
|---|---|
| `yinz-web/` | Native HTTP/1 listener, request policy, frozen sites and private password storage |
| `yinz-tunnel/` | QUIC server and client endpoints that pin each other's one-time certificate and resume within seconds after an outage or address change; the remote relay that serves one client and connects each of its streams to a session's Unix socket; the local helper that forwards a private Unix socket over one connection, a stream per accepted client; no workspace dependencies; linked by the `yinz` binary for the hidden `yinz remote-relay` (`src/remote_relay.rs`) and `yinz remote-tunnel` (`src/remote_tunnel.rs`) commands. `yinz-client` launches both for native remote windows with `remote_transport "quic"` |
| `yinz-server/` | Session bootstrap, client routing, server thread |
| `yinz-screen/` | Screen thread: tabs, focus, overlays, rendering to clients |
| `yinz-pty/` | Pty thread: spawning and supervising pane processes |
| `yinz-tab/` | `Tab`: pane composition, focus, pane tabs, swap layouts, mouse, pane groups, clipboard |
| `yinz-panes/` | `Pane` trait, panes and `PaneEnvironment`, pane managers with their shared `PaneManagerContext` and `PaneUpdate` broadcasts, frames, layout application; no command palette |
| `yinz-command-palette/` | Native command palette and prompt picker, owned by the screen and drawn over the tab; holds the agent timeline, Markdown and fuzzy-matching dependencies the pane layer does not need |
| `yinz-bus/` | Thread instructions, senders, OS API contract, background jobs |
| `yinz-server-os/` | OS API backend: ptys, supervisors, remote panes, client writers |
| `yinz-routing/` | Action dispatch and completion waits |
| `yinz-plugin-host/` | Runner registry, manifest preparation, supervised plugin processes, host commands, events, pipes and jobs |
| `yinz-plugin-protocol/` | Engine-free public v1 messages, framing, sessions, command, event and reply codecs, the permission each command needs and schema |
| `yinz-plugin-sdk/` | Rust parent and named worker hooks, public v1 stdio runner and in-memory testing host |
| `yinz-plugin-authoring/` | Manifest checks, repository installation and plugin logs |
| `yinz-process/` | Pane supervisors, local/remote protocols, SSH |
| `yinz-codex/` | Codex conversation-to-pane binding for `yinz agent codex` |
| `yinz-terminal/` | Terminal emulation (`Grid`) and output serialization; drives the graphics engine and emits host queries |
| `yinz-terminal-graphics/` | Kitty graphics and Sixel protocol engine; re-exported as `yinz_terminal::panes::{kitty_graphics, sixel}` |
| `yinz-client/` | Input handling and terminal I/O; SSH bootstrap, discovery and forwards for remote sessions (`remote_sessions`), and the QUIC tunnel that replaces the forward of a native window, with its fallback to SSH (`quic_tunnel`) |
| `yinz-types/`, `yinz-runtime/`, `yinz-storage/` | Shared models (session, update, web, render, text and UI models; re-exports the core, agent, layout and plugin contracts at their old paths), host services (`RuntimePaths`, `RuntimeContext`), persistence |
| `yinz-core/` | Identities (`internal_ids`, including `AttachmentGeneration`, and `pane_id`), key, coordinate and geometry primitives (`keys`, `position`, `pane_size`, `geometry`, `kitty_placeholders`), pane metadata limits (`pane_metadata`), shared value types (`command`, `units`, `secrets`, `tab_bar`) and the style, color and agent theme models (`style`, `colors`, `agent_theme`), re-exported at their `yinz_types::` paths; no workspace dependencies; agent contracts are in `yinz-agent-types`; layout contracts are in `yinz-layout-types`; plugin contracts are in `yinz-plugin-types` |
| `yinz-agent-types/` | Agent contracts: hook events and hook model, control and launch models, provider descriptors and registry, tracking, tool capture and `program_status`; re-exports `yinz_core::agent_theme` as `theme`; re-exported at `yinz_plugin_types::agent` (which adds `history`), and so at `yinz_types::agent`, and at `yinz_types::program_status`; depends only on `yinz-core` |
| `yinz-layout-types/` | Layout contracts: the layout tree, run commands, plugin locations and aliases, git plugin descriptors, pane tabs, multipanes and overlay placement; re-exported at `yinz_types::input::{layout, command, git_plugin, plugins}`, `yinz_types::{pane_tabs, multipane}` and, for `PluginTag`, `OriginatingPlugin`, `OverlayKind`, `OverlayPlacement` and `validate_background_opacity`, `yinz_types::data`; depends only on `yinz-core` and `yinz-agent-types`; does not link `url`, so code that parses URLs lives in `yinz-plugin-location` |
| `yinz-plugin-types/` | Plugin and action contracts: `Event`, `PluginCommand` and the other `data` models, `Action`, options, keybinds, hooks, context menus, the command palette, plugin data, agent history, mouse events, notifications, configuration edits, project providers, session destinations and compact byte payloads; re-exported at their `yinz_types::` paths, including `yinz_types::input::{actions, keybinds, options, hooks, context_menu}`; depends only on `yinz-core`, `yinz-agent-types` and `yinz-layout-types`; its normal dependency tree is the one a plugin SDK links |
| `yinz-errors/` | Error prelude, `YinzError` and loggable-error helpers, free of host services |
| `yinz-agent-runtime/` | Agent launch, hooks, reports and registry; paths arrive through `AgentEnvironment` |
| `yinz-plugin-location/` | Plugin URL parsing on the layout contracts, Git plugin descriptor parsing and validation (`git_plugin_from_descriptor`, `validate_git_plugin`) and plugin location URLs (`location_url`); depends on `yinz-layout-types`, not `yinz-types`; re-exported as `yinz_runtime::plugin_location` |
| `yinz-key-codec/` | Kitty and legacy key encoding and decoding, vendored termwiz input parser |
| `yinz-host-protocol/` | Host-query and desktop-notification (OSC 9/99/777) types shared by terminal, bus and screen |
| `yinz-config/`, `yinz-ipc/` | Config and client/server transport |
| `yinz-project-config/` | Agent-exit settings in `.yinz/agent-exit.kdl` |
| `yinz-builtins/` | Rust SDK builtin registry, plugins and web assets |
| `yinz-session/`, `yinz-cli/` | Session lifecycle, serialization, CLI |
| `yinz-tile/`, `yinz-tile-utils/` | Plugin-facing API |
| `yinz-tile-markdown/` | CommonMark to styled terminal lines for plugins |
| `yinz-test-support/` | Condition waits and warm scripts for tests |
| `default-plugins/` | Native agent and project-data libraries shared with the host |
| `default-plugins/project-data/` | Agent store seam, entity schemas, project registry, agent pane model and its classification (`agent_pane`); re-exported by `agent-proto`, linked by the plugin host and `yinz-builtins` |
| `default-plugins/project-store/` | Bundled Rust SDK plugin for `yinz action project-list`, `project-remember`, `project-rename`, `project-merge` and `project-forget`, archive queries and project labels, with its typed store API |
| `yinz-integration-tests/` | Whole-app tests |
| `src/tests/e2e/`, `yinz-server/tests/` | Docker E2E and remote-pane tests |
| `docker/` | Test containers |
| `xtask/` | Build and test commands |

## Conventions

- Use the full Yinz pane ref (`YINZ_PANE_REF`) wherever a command or workflow
  needs to identify a terminal pane. Carry that ref through retries and resolve
  it in the owning server when acting on the pane.
- Return `Result` instead of unwrapping. Import
  `yinz_runtime::errors::prelude::*` (or `yinz_errors::prelude::*` in crates
  that must not depend on `yinz-runtime`), add `.context(...)` to every `Result`,
  use `anyhow!()` for ad-hoc errors, and log with `.non_fatal()`.
- Resolve paths and host identity once, at the composition root, as
  `RuntimePaths` and `RuntimeContext`, and pass them down. Session threads read
  them with `senders.context()?`. Library code does not read path environment
  variables or process-wide path statics.
- Fix lint warnings or use `#[expect(lint, reason = "…")]` on the affected item.
  `cargo x lint` rejects file-level `allow`/`expect`, including through
  `cfg_attr`, unless `FILE_LEVEL_ALLOWS` in `xtask/src/lint.rs` records a reason.
  Put workspace-wide lint exceptions and their reasons in
  `[workspace.lints.clippy]` in `Cargo.toml`.
- Put tests in adjacent `unit/` directories, not top-level `tests/`.
  Review `.snap` diffs and commit snapshot updates for intentional changes.
- After changing protobufs in `yinz-ipc/src/client_server_contract/` or
  `yinz-ipc/src/nested_session_contract/`, regenerate with `cargo x proto`.
- Debug logs: `$TMPDIR/yinz-<UID>/yinz-log/yinz.log`, truncated at 100KB.
  `--debug` also dumps raw pty bytes per pane.

## Shared plugin data

One SQLite `plugin-data.db` serves all local servers using the same data directory.

- Scope rows about a session's own panes and tabs, such as registered kinds and
  project assignments, by **`host_id` and session incarnation**, using
  `store::SessionRows`. The incarnation (`PluginIds.session_incarnation`) lasts from
  a session's creation to its end, through renames and live updates.
- Scope rows that outlive the session, such as runs, by **both `host_id` and
  `yinz_session_name`**, using `agent_proto::agents::rows::Owner`.
- Carry the values of `PluginIds` from startup. Do not call `get_plugin_ids()` in
  library code: it reads real stdin in native tests.
- An empty `host_id` marks legacy data. Preserve legacy runs and import markers
  when adding host-specific claims (`store::import_recorded`). Delete legacy
  summaries; leave legacy jobs alone. Never change `agent_latch` or
  `agent_assignment` rows: only the import into `SessionRows` reads them. Use
  `store::host_or_legacy` only for readers that accept legacy rows
  (`rows::owned_or_unclaimed`, or `run_history::Filter::pred` with a session).
  `rows::owned_by` and jobs require strict host equality.
- Guard read-modify-write `Put`/`Update` operations with `expect_rev` set to the
  **revision the value's author read**. Do not re-fetch it just before writing.
  Conflicts return `DataError::Conflict` and roll back the batch. Include `rev`
  in selected columns and carry it through edits. Setting a flag alone does not need a guard.
- Watches see commits from every local server using the same database. The host
  checks SQLite's `data_version` every 250 ms while watches exist, then compares
  their query results. Allow additional time for queries and event delivery.
  Updates can coalesce into the latest result per watch, as with local refreshes.
  Local commits do not cause duplicate polling events. No database polling runs
  after the last watch is removed.

## Plugins, hooks, and skills

The 22 builtin SDK factories ship in the binary. Rebuild Yinz for code changes
and install web static assets separately. External plugins run as v1 processes
declared in `plugin.kdl`. See [migration](docs/PLUGINS.md#migrating-from-steel)
and [per-plugin checks](docs/PLUGIN_TESTING.md#installed-builtin-coverage).
Keep historical trace keys stable when editing replay tests.

- Before changing the plugin runtime or SDK, read
  [its local instructions](yinz-plugin-host/src/plugin_process/CLAUDE.md).
- For Kitty graphics conformance, read
  [the graphics instructions](yinz-terminal-graphics/src/kitty_graphics/CLAUDE.md).
- For render benchmarks, use [the bench skill](.agents/skills/bench/SKILL.md).
- `yinz hooks install` connects Claude/Codex state hooks to
  `yinz action agent-report`, updating `PaneInfo.process.agent` and notifying plugins.
  This differs from the session `hooks { … }` config in `yinz-plugin-types/src/input/hooks.rs`.
- `yinz skills list/show/install` manages portable skills for external coding agents.
  Implementation: `src/portable_skills.rs`.
