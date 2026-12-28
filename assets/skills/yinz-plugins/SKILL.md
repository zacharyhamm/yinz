---
name: yinz-plugins
description: Author, check, test, reload, and diagnose Yinz manifest and Rust plugins using bundled SDK documentation and the installed Yinz CLI.
---

Read one bundled chapter at a time, e.g. `yinz plugins docs guide | jq -r .content`.
Only `yinz plugins docs schema` outputs raw JSON Schema.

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

Review the runner, build command and code. They run as the server user.
Grant only required permissions. Yinz grants them without prompting.
Use `exec` with a command or a configured runner with an entrypoint.
Declare `pane` for a visible plugin.

For Rust, follow **Start outside the workspace** and **Test without a session**
in `sdk`. The Harness needs `test-support`. The `guide` chapter includes
the workspace clock example. For other languages, follow `runners`.

The static check runs no code. Check its exit status even with JSON.
Run `--handshake` only on a built runner advertising `describe`.

```sh
yinz plugins check ./panel/plugin.kdl --json
yinz plugins check ./panel/plugin.kdl --handshake
```

`start` loads in the background. `reload` replaces a loaded instance in
place and discards in-memory state. Both report scheduling. Check status,
`latest_error`, permissions and subscriptions before assuming success.

```sh
yinz --session main plugins start file:///absolute/path/panel/plugin.kdl
yinz --session main plugins list --running --json
yinz --session main plugins stop file:///absolute/path/panel/plugin.kdl
```

Check the ID, location and configuration before reloading or stopping.
For ambiguous targets, pass the exact settings, e.g.
`--configuration-json '{"shared":"true"}'`. Use `plugins log TARGET` for
diagnostics. Historical logs can cover several runs.

## Commands and keys

Check `commands` in the running list. If a plugin registered the guide's
`pr.open` example, pass a number. A failed call exits nonzero. After
`stopped` or a timeout, check what ran before retrying.

```sh
yinz --session main plugins call pr.open '42'
yinz --session main plugins keys
```

`plugins keys 'Ctrl y'` shows bindings for one key across modes for the
last active client. `plugin: null` means a configured binding. The palette,
interceptors and key layers can still consume an unbound key.

Use the shared `host-command` alias. Starting `yinz:host-command` directly
omits sharing and cannot register `yinz.host`. Wait for registration.

```sh
yinz --session main plugins start host-command
yinz --session main plugins call yinz.host '{"GetPaneInfo":{"Terminal":1}}'
```

Use explicit pane and tab IDs. Check `PluginCommand` and `CommandReplies`
in `schema`. A `null` reply can mean acceptance only. See **Run a host
command from the CLI** in `guide` for refused commands.

To call another plugin, grant `MessageAndLaunchOtherPlugins`, subscribe
to `CustomMessage` and send `CallCommand`. Set a timeout for the
`command-result` message. A silent provider sends none.
