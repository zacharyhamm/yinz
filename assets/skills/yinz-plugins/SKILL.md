---
name: yinz-plugins
description: Author, check, test, reload, and diagnose Yinz manifest, Rust and Steel Scheme plugins using bundled SDK documentation and the installed Yinz CLI.
---

Read the JSON `content` offline. Start with the guide for selection, build,
permissions, logs and complete Rust clock files. Use runners for `plugin_runners`
registration and the no-SDK example, protocol for v1 frames, sdk for Rust
and Steel, testing for suites and repositories for Git entrypoints.

```sh
yinz plugins docs index
yinz plugins docs guide
yinz plugins docs runners
yinz plugins docs protocol
yinz plugins docs sdk
yinz plugins docs testing
yinz plugins docs repositories
yinz plugins dir
yinz plugins list
```

## Manifest plugins

Use trusted programs only. Set `runner` to `exec` with a command or a
configured name with an entrypoint. Declare `pane` for a visible plugin
and grant only required permissions. Grants are fixed without a prompt.
Edit directly and use the language's own unit tests. For Rust start with
`testing::Harness` without a session. See **Test without a session** in
`yinz plugins docs sdk` for the `test-support` dev-dependency. Then build and
stage the clock as shown in guide. Static checks run no build. Probe only a built runner
supporting `describe`. If multiple configurations share a URL, use the
exact configuration for start and stop. Before stopping by ID, confirm
that the ID returned by `start` matches the intended location and
configuration in the running list.

```sh
yinz plugins check ./panel/plugin.kdl --json
yinz plugins check ./panel/plugin.kdl --handshake
yinz --session main plugins start file:///absolute/path/panel/plugin.kdl
yinz --session main plugins list --running --json
yinz --session main plugins stop file:///absolute/path/panel/plugin.kdl
```

## Steel Scheme

Use confined `require` imports and the built-in Scheme SDK.

```sh
yinz plugins write clock.scm --file clock.scm
yinz plugins check clock.scm --json
yinz plugins test clock.scm --json
yinz --session main plugins start clock.scm
yinz --session main plugins reload clock.scm
yinz --session main plugins list --running --json
yinz plugins log clock.scm --lines 80
```

`write` formats and checks before publishing. Existing source requires
`--overwrite`; a backup is retained. Source input can be `--file -`. Prefer
checked edits when matching a specific old fragment:

```sh
yinz plugins edit clock.scm --file changes.json
```

The edit file is an array of `{old_string,new_string,replace_all?}` objects.
Each replacement must match exactly once unless `replace_all` is explicit.
The batch is checked and formatted before writing. Missing or ambiguous matches,
compiler errors, and stale source during checking leave the original intact.

A Steel plugin has a pane only if its entry file has a literal top-level
`(yinz-declare-pane)` or `(yinz-declare-pane-unless "KEY" "VALUE")`. Without one it
runs headless: no pane, no `render`, and own-pane commands such as `HideSelf` or
`SetSelectable` fail. `plugins check` prints `pane: always|unless KEY=VALUE|none`
and warns about these mistakes. Running status reports `pane`.

## Managing either kind

Use `plugins start TARGET` to load a background plugin. Use `plugins reload TARGET`
to reload an existing identity in place, or `plugins stop TARGET` to unload it.
Targets accept names, aliases, paths, URLs, and `plugin_N`. Select an exact
configuration with `--configuration-json '{"shared":"true"}'` when needed.
No Agent plugin is required. `reload --headless` remains a compatibility spelling.
Reloading a missing target fails with `not loaded; use plugins start`.

Steel permission requests appear in a host-owned modal. Loading and permission requests
preserve pane focus and background placement. Start and reload report scheduling.
Use `plugins list --running --json` to inspect loading, pending permissions, or
failure. `plugins log` reports runtime status and labels historical log output.

`plugins check --json` emits structured diagnostics even on failure. Always check
process status. Use `plugins test --help` for test selection and bounded timeouts.
Reload discards in-memory state. Verify persisted data and subscriptions when relevant.
