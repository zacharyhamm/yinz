---
name: yinz-plugins
description: Author, check, test, reload, and diagnose Yinz manifest and Rust plugins using bundled SDK documentation and the installed Yinz CLI.
---

Read the JSON `content` offline. Start with the guide for selection, build,
permissions, logs and complete Rust clock files. Use runners for `plugin_runners`
registration and the no-SDK example, protocol for v1 frames, sdk for Rust, testing for suites and repositories for Git entrypoints.
The `schema` section prints the raw protocol JSON Schema instead of `content`. It is about 700 KB,
so redirect it to a file: `yinz plugins docs schema > plugin-protocol-v1.schema.json`.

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

## Managing plugins

Use `plugins start TARGET` to load a background plugin. Use `plugins reload TARGET`
to reload an existing identity in place, or `plugins stop TARGET` to unload it.
Targets accept names, aliases, paths, URLs, and `plugin_N`. Select an exact
configuration with `--configuration-json '{"shared":"true"}'` when needed.
No Agent plugin is required. `reload --headless` remains a compatibility spelling.
Reloading a missing target fails with `not loaded; use plugins start`.

Start and reload report scheduling.
Use `plugins list --running --json` to inspect loading, pending permissions, or
failure. `plugins log` reports runtime status and labels historical log output.
The same JSON shows event subscriptions, granted permissions, hook bindings, and which
plugin receives each client's unbound keys.

Call a command that a running plugin registered and print its reply:

```sh
yinz --session main plugins call pr.open '{}'
```

`plugins list --running --json` shows the commands. A failed call exits nonzero with the
reason on stderr. After `stopped` or a timeout the outcome is unknown, so check before
calling again.

Show what each key does and which plugin bound it, as JSON:

```sh
yinz --session main plugins keys
```

Use this to choose a free key for a plugin's default binding. `plugins keys 'Ctrl y'` checks one
key in every mode, and an empty `keys` list means that no mode binds it. `plugin` is the ID of
the plugin whose default is in effect, or `null` when the configuration bound the key. The
bindings are those of the last active client. The command palette, key interception and key
passthrough can still take a key first.

The builtin `host-command` runs one host command, given as `PluginCommand` JSON, and prints
its JSON reply:

```sh
yinz --session main plugins start host-command
yinz --session main plugins call yinz.host '{"GetPaneInfo":{"Terminal":1}}'
```

Start it by this alias. An instance started as `yinz:host-command` is not shared, so it cannot
register `yinz.host` and stops. `yinz plugins docs schema` has the command and reply shapes.
Name panes and tabs by ID, since other commands act for the client that last pressed a key.
`null` means that the command was accepted, not that it took effect. `ExecCmd`, and commands
that need no permission or that answer by a later event, are refused with the reason.

A plugin calls another plugin's command with `CallCommand`. It needs the
`MessageAndLaunchOtherPlugins` permission and a `CustomMessage` subscription. The result
arrives later as a `command-result` message, and never if the provider stays silent, so set
a timeout. See "Call a command from another plugin" in the plugin guide.

`plugins check --json` emits structured diagnostics even on failure. Always check
process status.
Reload discards in-memory state. Verify persisted data and subscriptions when relevant.
