# Yinz review dimensions

Use the [review standards](review.md) and current [repository instructions](../../../../AGENTS.md).
Check only what the change affects. A dimension creates no testing obligation
by itself. When useful, cite its name in `description` and its source alongside
the affected code in `evidence`. Never add a `category` field.

## build-isolation

Do builds and checks use the current worktree's binary and private `target/`?
Check [build isolation](../../../../AGENTS.md#build-and-test) for shared outputs,
copied metadata and target directory overrides.

## test-selection

Do [focused checks](../../../../AGENTS.md#arguments-and-test-selection) exercise
affected callers? For `yinz-server-os`, include relevant backend, server, root
binary and integration plugin-session tests. Check [remote spawning](../../../../docs/REMOTE_SESSIONS.md#verification)
when applicable. Review never authorizes full suites.

## test-synchronization

Can a test pass before the expected state or render content arrives? Check
[wait predicates, fixtures and timeouts](../../../../AGENTS.md#failures-and-test-timing),
especially fixed render counts and slow first executions.

## platform-portability

Do child waits, socket retries, path comparisons and test commands handle
[macOS and Linux differences](../../../../AGENTS.md#platform-constraints)?

## plugin-data-ownership

Can a read, write, claim or cleanup cross hosts or session incarnations?
Check durable owners, migrations and [legacy row handling](../../../../AGENTS.md#shared-plugin-data).

## plugin-data-revisions

Does each read-modify-write carry the author's original `rev` to `expect_rev`?
Check [conflicts and watch delivery](../../../../AGENTS.md#shared-plugin-data),
including coalesced updates from other servers.

## generated-artifacts

Are IPC protobuf outputs current? Do [snapshot changes](../../../../AGENTS.md#conventions)
reflect intended behavior? For plugin wire changes check the
[generated schema and tables](../../../../docs/PLUGIN_PROTOCOL.md#public-v1-json-schema).

## lint-expectations

Do [lint exceptions](../../../../AGENTS.md#conventions) have a specific reason
and the narrowest applicable scope?

## local-area-instructions

For runtime or SDK changes, check [runner authority, lifetime and compatibility](../../../../yinz-plugin-host/src/plugin_process/CLAUDE.md).
For Kitty conformance check the [graphics rules](../../../../yinz-terminal-graphics/src/kitty_graphics/CLAUDE.md)
and [documented decisions](../../../../yinz-terminal-graphics/src/kitty_graphics/mod.rs).

## documentation-and-skills

Can users follow affected [guides](../../../../docs/), [skills](../../)
and examples? Check changed defaults, commands and public contracts.
Report concrete mismatches within scope.
