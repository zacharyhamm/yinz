# Yinz

[Yinz](docs/features/README.md) is a Rust terminal multiplexer with client/server
IPC, KDL configuration and protocol v1 plugins.

## Build and test

Run `cargo x` from the root. Install the [build tools](README.md#from-source)
and `cargo-nextest`. Web and xterm tests need Node.js 20 or newer. Git plugin
tests need `git daemon`. Linux update tests need `strip`. In workspace-wide
Linux runs, `yinz-display` tests need `libwayland-client`.

- **Isolate builds.** Build each worktree's binary in its own real `target/`
  before testing. Never share or symlink `target/`, hardlink mutable artifacts
  or copy workspace binaries or build metadata between checkouts. Never set
  `CARGO_TARGET_DIR` or change `build.target-dir`.
- **During development**, test changed behavior and affected callers.
  Full suites require an explicit user request, even for handoffs and PRs.
  This overrides broader local test instructions.
- **For local merges**, rebase onto current local `main`, pass `cargo x ci check`
  on that commit, then fast-forward `main`. Skip CI only at the user's explicit
  request for that merge. Record the request. The [lifecycle](docs/ISSUE_LIFECYCLE.md#parallel-development-and-serialized-integration)
  may test a merge on the one ahead of it. Every commit must still pass on the
  exact base it lands on.

```sh
cargo x build
cargo x format --check
cargo x lint
cargo x proto --check
cargo x ci regressions
cargo x ci regressions --run
cargo x ci packages
cargo x test -p yinz-screen -E 'test(/^screen::screen_tests::tabs::/)'
cargo x integration-test -E 'test(resize)' -j 16
```

### Arguments and test selection

- Put xtask flags before nextest options (`--no-capture`, `-j N`). Packages
  narrow doctests. Names and filters skip them. Omit `--target` for bare
  `cargo test`, which shares process state.
- Request sandbox escalation on the first attempt for TCP or Unix socket tests.
  Check competing runs before integration tests. Use 16 workers, 4 on small or busy hosts.
- Most in-process tests fake the OS. For `yinz-server-os`, cover the backend,
  server, root binary and integration plugin sessions. Include [SSH tests](docs/REMOTE_SESSIONS.md#verification)
  when remote spawning changes.

### Failures and test timing

- Work in this branch and worktree unless directed otherwise. Record,
  investigate and fix failures, flakes and timeouts even after a passing rerun.
- Wait for conditions with `yinz_test_support::Watched::wait_until`. For renders
  wait for content (see `wait_for_settled_render`). Count only controlled
  batches and explain why scheduling cannot change the count.
- Use `synced_fixture_parent()` for small sync-heavy fixtures and
  `write_warm_script` for executable stubs. Allow slow first runs on macOS.
  Avoid new sleeps and bulk conversions.

### Special suites

`cargo x ci check` runs [every phase](xtask/src/ci.rs) despite failures.
See [regression checks](docs/CI_REGRESSIONS.md) for the inventory and
`cargo x ci previous-release`. Run [Docker SSH and QUIC recovery](docs/REMOTE_SESSIONS.md#verification),
[Linux desktop](docs/native-terminal.md#real-process-acceptance),
[browser](docs/PLUGIN_TESTING.md#builtin-web-app) and Docker terminal tests separately.
Use the [bench skill](.agents/skills/bench/SKILL.md) for render benchmarks.
Run `cargo x ci miri` (nightly) after changing [unsafe code](docs/UNSAFE.md).

```sh
# Docker terminal tests
cargo x ci e2e --build
docker compose up -d --build
cargo x ci e2e --test tests::e2e::
```

### Platform constraints

- On macOS, poll `waitpid` with `WNOHANG` for continued children. Blocking waits
  and `SIGCHLD` miss them. Canonicalize paths before comparing (`/tmp`, `/var`).
- A full Unix socket backlog returns `ECONNREFUSED` on BSD and `EAGAIN` on Linux.
  Retry for `IPC_CONNECT_TIMEOUT` before treating a BSD socket as stale.
- Use `/usr/bin/true` on both platforms.

## Conventions

- Carry the full `YINZ_PANE_REF` through retries. Resolve it on the owning server.
- Resolve paths and host identity once. Pass `RuntimePaths` and `RuntimeContext`
  down from the composition root. Session threads use `senders.context()?`.
  Libraries must avoid path environment variables and process-wide path statics.
- Return `Result`. Import `yinz_runtime::errors::prelude::*` or, where runtime
  is forbidden, `yinz_errors::prelude::*`. Add `.context(...)` to every result.
  Use `anyhow!()` for ad hoc errors and `.non_fatal()` for logging.
- Fix warnings or use item-level `#[expect(lint, reason = "…")]`. Justify file
  exceptions in `FILE_LEVEL_ALLOWS` (`xtask/src/lint.rs`) and workspace
  exceptions in `[workspace.lints.clippy]`.
- Put tests in adjacent `unit/` directories. Review and commit intentional
  snapshots. Run `cargo x proto` after IPC protobuf edits.
- `${TMPDIR:-/tmp}/yinz-<UID>/yinz-log/yinz.log` rotates at 16 MiB.
  The previous log is `yinz.log.old.0`. `--debug` also captures sensitive raw pane output.

## Shared plugin data

Local servers share one SQLite `plugin-data.db` per data directory.

- Pass startup `PluginIds`. Never call `get_plugin_ids()` in library code.
  It reads real stdin in native tests.
- Use `store::SessionRows` for panes and tabs (`host_id`, `session_incarnation`).
  The incarnation survives renames and updates. Use `agent_proto::agents::rows::Owner`
  for durable runs (`host_id`, `yinz_session_name`).
- Empty host IDs mark legacy data. Preserve runs and import markers, delete
  summaries and leave jobs alone. Never modify `agent_latch` or `agent_assignment`.
  Only the import reads them. Use `store::host_or_legacy` only for
  `rows::owned_or_unclaimed` or a session `run_history::Filter::pred`.
  Jobs and `rows::owned_by` require strict host equality.
- For read-modify-write `Put` or `Update`, carry the original `rev` as
  `expect_rev`. Never refetch it before writing. Conflicts roll back the batch.
  Setting a flag alone needs no guard.
- Watches can coalesce commits. Allow 250 ms for `data_version` polling plus
  query and delivery time. Polling ends with the last watch.

## Plugins, hooks, and skills

- Read the [plugin rules](yinz-plugin-host/src/plugin_process/CLAUDE.md)
  before editing the plugin runtime or SDK. Preserve replay keys. Rebuild for
  builtin changes. [Install](README.md#from-source) to update web assets.
- For Kitty conformance read the [graphics rules](yinz-terminal-graphics/src/kitty_graphics/CLAUDE.md).
- `yinz hooks install` sets up [agent reports](docs/AGENT_CLI.md).
  Configure [session hooks](docs/features/plugins.md#respond-to-events) in KDL.
  `src/portable_skills.rs` embeds [portable skills](assets/skills/).
