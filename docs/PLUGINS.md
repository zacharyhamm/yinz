# Plugin lifecycle and permissions

Use a [manifest](#file-locations-and-manifests) for external plugins.
Use `exec` with a program that speaks v1, including the [Rust clock](#rust-clock).
For a shared interpreter, register its command in `plugin_runners` and select
that name with an entrypoint in `plugin.kdl`. See [registration and the
walkthrough](PLUGIN_RUNNERS.md#runner-walkthrough) in `yinz plugins docs runners`.
Use `yinz plugins docs sdk` for the [Rust SDK and Harness](PLUGIN_SDK.md#rust-sdk),
`yinz plugins docs testing` for [session tests](PLUGIN_TESTING.md) and
`yinz plugins docs repositories` for [Git selection](GIT_PLUGINS.md).
The installed `guide` section includes all four Rust clock files at the end.

## Overlay plugin tabs

The overlay contains Agents by default. Set `overlay_tab_plugins`
in `config.kdl` to replace the list:

```kdl
overlay_tab_plugins {
    agents label="Agents"
    "file:/path/to/panel/plugin.kdl" label="Custom"
}
```

Entries follow the configured order. Each entry names a plugin alias or location.
Aliases provide plugin configuration and the working directory. An omitted label
uses the entry name. Malformed entries, invalid aliases, known unsupported files
and duplicate resolved locations are configuration errors. A known directory
and an alias for its `plugin.kdl` count as one location.

When a relative `file:` target is absent at parse time, the parser lacks the
session's plugin directories. Even `file:missing.wasm` could name a directory.
Yinz keeps that spelling for lookup when the tab loads. A still missing or
unsupported target fails then, before runner validation.
Use `overlay_tab_plugins {}` to disable grouping.

`LaunchPlugin` and `LaunchOrFocusPlugin` open the group and select the requested
plugin. These actions also work when sent by another plugin. Plugin commands such
as `OpenPluginPaneFloating` use the same launch handling. Unloaded tabs load when
selected and use the normal permission checks. No separate overlay command is required.
Explicit layout panes, explicit destination tabs, background loads, and pane
replacements keep their requested placement. Plugins outside the list launch normally.

The first launch merges explicit plugin configuration into the requested tab. Later
launches select tabs without changing the group's configuration. Caller cwd and
terminal metadata are captured when the group is created and retained for lazy tabs.

When `OpenPluginPaneFloating` matches a configured slot by plugin location,
it can immediately return the slot's existing Plugin ID with its existing
configuration and coordinates. The first slot and later unloaded slots load
through the pane tab's placement request. The slot can acknowledge a Plugin
ID while Git preparation, declaration, or initialization is still pending.
A later failure or retirement can make that ID unusable. If a slot fails
or closes without an affected ID in its completion, the command returns bare
null. A configured slot requires a pane declaration and is retired with the
plugin unloaded when the declaration is absent. See the
[protocol launch replies](PLUGIN_PROTOCOL.md#pane-and-agent-launch-replies).

Reloading configuration leaves an existing group's descriptors and running plugins
unchanged. Hiding and revealing the group preserves it. Close the group and launch
it again, or restart the session, to apply a changed list.

## Default text size

`plugin_text_sizes` in `config.kdl` picks the text size that a plugin's tiled and
floating panes start with in a native window:

```kdl
plugin_text_sizes {
    files "compact"
    "file:my-panel" "compact"
    "yinz:strider" "125%"
}
```

An entry names a plugin alias or location and takes a percentage of the window's font
size: `"50%"`, `"60%"`, `"70%"`, `"80%"`, `"90%"`, `"100%"`, `"110%"`, `"125%"`,
`"150%"`, `"175%"`, `"200%"`, `"250%"` or `"300%"`. `"compact"` is another name for 80%
and `"normal"` for 100%. Zooming the window keeps the proportion. The entry
covers every pane of that plugin, whatever name the pane was launched by. Plugins
without an entry are normal, except the builtin bars. The tab bar is compact in current
windows, and the status bar, the compact bar and pane titles take the size of the tab
bar. `tab-bar "normal"` changes them all. An entry for `status-bar` or `compact-bar`
sets that bar alone. Overlay panes and ANSI terminals
always use normal text, and native windows from before these percentages show only 80%. See
[scaled panes](native-terminal.md#scaled-panes-928) for the other cases that stay
normal.

Each window can choose another size for its focused tiled or floating pane with the
[text size shortcut](native-terminal.md#text-size-of-one-pane). The choice wins over
the default until the window resets it, the pane closes or the window detaches.

Panes that cannot be focused, such as the tab bar, status bar and compact bar,
take their size only from `plugin_text_sizes`. Changing an entry changes the pane in
every native window of the session.

Yinz looks a relative `file:` entry up as it does a launch: at its declared path,
then in the user and the site plugin directory. It does this at startup and on each
configuration reload. After installing or moving a plugin, reload the configuration
to give it its default.

Two entries can name one plugin, for example by its alias and its path. If they
disagree, the plugin is normal, whatever their order. An entry that matches no
plugin is skipped. Both leave a warning in the log, and the other entries still apply.

## File locations and manifests

Yinz tries the declared path first. For a missing relative path it then tries
the user plugin directory and finally the site plugin directory. Setting
`user_plugin_dir` explicitly disables site lookup. An existing invalid candidate
stops the search. Absolute paths have no fallback.

On Linux and macOS, when `file:tools` and `file:tools/plugin.kdl` select the
same `plugin.kdl`, they share ownership, cache and permission grants. With the
same configuration, `LaunchOrFocusPlugin` accepts either spelling in either
order. It focuses the existing pane with its edits intact or reuses the running
headless instance. This also works from an unrelated working directory when
only the user or site plugin directory contains `tools`. A different
configuration can start a separate instance. If the search order now selects
a different manifest, the running instance keeps its original identity until
a successful reload selects the new file.

Parent directories may be symlinks. The final manifest must be a regular
file named exactly `plugin.kdl` and cannot be a symlink.
[Git plugins](GIT_PLUGINS.md) require an explicit manifest entrypoint.

The host accepts `exec` or a configured runner name. Names are case-sensitive.
When a runner is unknown, `plugins check` lists the names in the effective
`plugin_runners` configuration. An empty list (`[]`) means no runners are
configured. Add the runner to `plugin_runners` or correct the spelling in the
manifest. For example, if the list includes `python`, change `runner "Python"`
to `runner "python"`. Yinz starts the runner in the manifest directory.
Only run trusted plugins. External programs run with the server user's access.
See [accepted permission names](PLUGIN_PROTOCOL.md#sdk-notation) under `type Permission`.
The manifest grants exactly the listed host permissions without a prompt.
Cached grants cannot change that set.
Supply a prebuilt executable or declare a trusted [build command](PLUGIN_RUNNERS.md#exec-with-build-example)
such as `build "cargo" "build" "--release"`. Yinz runs it from the manifest
directory before each fresh launch, later client instance and reload.
The timeout is 600 seconds. Reload is asynchronous and a second reload
during a build is refused. Stop cancels the build.

If your plugin uses [named workers](PLUGIN_RUNNERS.md#named-workers), list
them in the manifest, for example `workers "refresh" "index"`. The parent
and each worker process must advertise the `workers` capability at startup.
After editing, use `yinz plugins reload file:tools` to
read the new declarations. Use `yinz plugins stop file:tools` to stop it.

If a parent symlink moves from installation A to B, `file:tools` now targets B.
Find A's original ID with `yinz plugins list --running`. For example, if A is
`plugin_10`, use `yinz plugins reload plugin_10` to reread the location and
switch that instance to B, or `yinz plugins stop plugin_10` to stop A.
Starting B separately can leave both installations running.

## Migrating from Steel

External Scheme plugins and the Steel SDK have been retired. Yinz leaves
`.scm`, `.ss` and `.sld` files in place and ignores them during discovery.
An explicit script reference fails even if a manifest has the same name.
Back up your plugins and configuration on each host before editing.
Remove or rename the reserved `steel` key in `plugin_runners` first.
Then update affected manifests to use `runner "exec"` with a v1 executable
or a [trusted configured runner](PLUGIN_RUNNERS.md#configured-runner-example).
Renaming a runner alone cannot convert Scheme code. See the
[SDK migration table](PLUGIN_SDK.md#porting-scheme-plugins) and
[Rust clock](PLUGINS.md#rust-clock) for a working example.

Port the plugin to the Rust SDK or a public v1 runner. Declare its command,
pane, workers, permissions and any agent provider JSON in `plugin.kdl`.
Use native tools to edit, format and test the code. Run
`yinz plugins check ./panel/plugin.kdl` before loading it.
Update aliases, background loads, hooks, keybindings, layouts, saved session
inputs and remote launch commands on each host. Git aliases need an explicit
`entrypoint="plugin.kdl"` or a relative path such as `src/plugin.kdl`.
For web customization, set the builtin web alias title or configure
`web { plugin "…" }` with a manifest that publishes the site.

Remove `yinz:repl` from layouts and replace local and remote `yinz repl`
scripts with your language’s own tooling.

### Cleaning up an older OpenCode installation

Yinz no longer ships OpenCode support. Back up your KDL files and remove
`agent-opencode` aliases, `yinz:agent-opencode` load entries and OpenCode
defaults. Leftover builtin sources cannot register a builtin. Explicit file
plugins and independently registered providers still work. Saved history stays
readable. Old hooks can still send flat reports.

On each local and remote host, back up `opencode/plugin/` and `opencode/plugins/`
under `$XDG_CONFIG_HOME` (default `~/.config`). Inspect `yinz.js` for the
`yinz-opencode-plugin` marker and legacy `hocus.js` for `hocus-opencode-plugin`.
Remove only verified, unmodified generated files. Keep custom hooks and settings.

## Panes are declared

For a manifest plugin, put one of these declarations in `plugin.kdl`.

- `pane` always gives the plugin a pane.
- `pane unless="view" value="headless"` gives it a pane unless the load configuration
  sets `view` to exactly `headless`.

Omit `pane` to run headless. The runner must support `render` whenever the
declaration gives the plugin a pane. Reload after editing the manifest.

Events tied to a pane such as `Key`, `Mouse`,
`PastedText`, and `Visible` never arrive, even when subscribed. `InterceptKeyPresses`
delivers keys as `InterceptedKeyPress` instead. Commands that need its own pane fail.

| Launch | Declared | Undeclared |
|---|---|---|
| `load_plugins`, `plugins start`, background `LoadNewPlugin`, headless hooks, pickers | Hidden pane record | No pane; events arrive by subscription |
| `LaunchPlugin`, `yinz plugin --`, `New*PluginPane`, foreground `LoadNewPlugin`, `start-or-reload-plugin` outside configured overlay slot selection | Pane as requested | Headless. When the declaration is known at acknowledgement, the CLI prints `<location> runs headless: it declares no pane` before `plugin_N` |
| `LaunchOrFocusPlugin` outside configured overlay slot selection | Focus or launch | Reuses a running headless instance. Only runners that support `pipe` receive the private `launch_or_focus` message. Replaces a failed or crashed instance or starts a new one headless if absent. |
| `yinz pipe --plugin`, keybind pipes, plugin messages to a missing destination | Floating, unfocused | Headless. Delivery requires runner support for `pipe`. A directed CLI pipe reports an error if support is missing. |
| `ReplacePane` hooks, in-place opens | In place | Headless; the target pane stays, even with `--close-replaced-pane` |
| Layouts, new tabs, resurrection, pane tabs, multipane children | The layout slot | Slot removed, one notification per location, plugin unloaded |
| `close-pane --pane-id plugin_N`, `ClosePluginPane` | Close, then unload | Unload |
| `focus-pane-id plugin_N` | Focus | Error: the plugin runs headless |
| Other actions and plugin commands naming `plugin_N` (rename, pin, float, move, resize, scroll, stack, break to a tab, hide, show) | Act on the pane | Error: the plugin runs headless. A plugin command with no reply logs it |

Read the last line for the ID. A fresh `yinz plugin -- file:tools` launch
that queues a manifest build returns only `plugin_N` before compilation
finishes, even for a local headless plugin. Git resolution can also return
the ID early. No headless note follows an early acknowledgement.

A foreground build briefly shows the initiating client its ID and a stop
command. For example, run `yinz plugins stop plugin_10` to cancel that launch
before placement. Each explicit `LaunchPlugin` can queue a separate build.

Find that ID in `yinz plugins list --running --json`. While `pane` is
`null`, the declaration is pending. A running plugin with `pane: false`
is headless. If the state is `failed`, read `latest_error` and check
`yinz plugins log plugin_N`.

An unreadable source, unresolved alias, failed clone, or invalid declaration can stop
a load before the declaration is known. A fresh foreground open that is still waiting
for placement leaves no pane. It reports the error to the acting client and fails any
pending launch completion. After an early acknowledgement, check status for the later failure.

A layout slot shows the error. A configured Git overlay can already have a pane when
Git preparation fails. The pane can keep its Plugin ID and show the error even if the
declaration is still unknown. Repeating the launch can select the same failed slot.
To retry the load, focus the pane tab bar and press `r`.

A multipane child's slot is removed instead, as for an undeclared child: the other child
stays in the container's place as its only pane, and the multipane ends.
A background start records it in runtime status and the log. A declared plugin shows later
failures in its pane. A headless plugin launched in the foreground notifies once per
load; one started in the background reports only through runtime status and the log.

Reload rereads the declaration. A plugin that drops it loses its pane quietly and keeps
running headless; a layout slot is removed and the plugin unloaded instead. A plugin that
gains a declaration gets a hidden record if it started in the background, otherwise an
unfocused floating pane. If a foreground launch failed before learning the declaration
and left no pane, a reload that finds a declaration opens its pane, unfocused, where
the launch asked for it. If that launch asked for in-place placement, the pane opens
floating on reload. If a configured overlay pane survived the failure, a reload that
finds a declaration uses its existing slot.

## Manage a plugin

Use session commands to manage a background plugin directly:

```sh
yinz plugins start ./palette/plugin.kdl
yinz plugins list --running --json
yinz plugins reload ./palette/plugin.kdl
yinz plugins log ./palette/plugin.kdl
yinz plugins stop plugin_10
```

Use `--session NAME` before `plugins` to select a session. These commands work without the Agent plugin.
Plain `plugins list` lists only `plugin.kdl` manifests in sorted `files`.
Each item in `manifests` has a path and either its declared runner or a parse diagnostic.
The `builtins` array lists the executable's registered `location` and `runner_kind`
(`sdk`). Without a configured managed directory, `directory`
is null and both source arrays are empty.

Use `plugins check TAG` to verify an SDK builtin's factory registration and see
its declared pane. JSON includes a `builtin` object with the same fields as the
catalog. This check works offline. `--handshake` requires a manifest.

### Check a manifest

```sh
yinz plugins check panel
yinz plugins check --file ./panel/plugin.kdl --json
```

For offline `plugins check`, the bare managed name `panel` selects
`panel/plugin.kdl`. Use a file URL or a configured alias to start it.

To check, probe and start the same manifest, use its absolute file URL throughout.
You can also use a configured manifest alias in all three commands. The alias
supplies its configuration to discovery.

```sh
yinz plugins check file:///absolute/path/panel/plugin.kdl
yinz plugins check file:///absolute/path/panel/plugin.kdl --handshake
yinz plugins start file:///absolute/path/panel/plugin.kdl
```

The static check validates the manifest, effective runner, launch and build commands,
entrypoint and provider JSON. It runs no build or runner. A missing launch file
that the build can produce gives a warning. Run the build yourself before probing.
The JSON report includes diagnostics, warnings, permissions, pane and outline entries
for the runner and workers when available. Errors return a failing exit status.

`--handshake` executes your selected runner. It reports the protocol version,
runner identity and capabilities, initializes the parent and requests `Describe`
within one 30-second startup deadline. It stops before `Load`. Unsupported
discovery, a different effective pane or missing required capabilities fail the check.

Edit sources directly and use the runner’s formatter and unit tests.
Run `yinz plugins check` again after changing the manifest.

`start` creates a background instance or returns the existing identity, including an instance that is loading or has failed.
`reload` replaces an existing runtime and rereads its source. It preserves the plugin ID, configuration, sharing, and pane placement.
A missing reload target fails with `not loaded; use plugins start`. `reload --headless` is a compatibility spelling for the same operation.
`stop` removes all client copies, registrations, subscriptions, pending requests, and any hidden pane record.

Lifecycle commands never reveal an existing pane or change focus. Background plugins that declare a pane retain hidden pane records for `ShowSelf`.
Undeclared plugins have no pane record.
The explicit `action start-or-reload-plugin` command retains its pane behavior for declared plugins.

## Select an identity

Lifecycle targets accept registered builtin tags, managed names, configured aliases,
paths, URLs, and IDs such as `plugin_10`. A configured alias takes precedence over
a bare tag, and a bare tag takes precedence over implicit managed source lookup.
Use a `yinz:` URL for a builtin or an absolute path for a manifest.
An identity consists of the normalized location and its configuration. File URLs, relative paths, percent encoding, and symlinks resolve to the same location.

For `plugins start` without `--configuration-json`, selection uses a unique existing identity first, then a unique `load_plugins` declaration, then alias defaults or empty configuration.
For launch selection the CLI includes declarations freshly read from disk. A new declaration can supply `shared true` before reconfiguration.
If more than one configuration matches, the command fails and lists the candidates. Select an exact configuration with:

```sh
yinz plugins reload ./palette/plugin.kdl --configuration-json '{"shared":"true"}' --json
```

The JSON object uses string values. `{}` selects empty configuration explicitly.
A shared plugin has one session runtime. A per-client plugin has one runtime for each interactive client.
When a client detaches, its runtimes run `BeforeClose` and `unload` as at an unload, then end. See
[When cleanup runs](PLUGIN_SDK.md#when-cleanup-runs) for the time limits.
Lifecycle operations apply to the selected identity across the session.

## Read runtime status

Use `plugins list --running --json` to inspect locations, configurations, background placement, panes, sharing, client copies, pending permissions, errors, and [named commands](#named-commands).
Use `plugins status TAG` for a builtin, or pass a builtin alias, a `yinz:` URL, or
an instance ID in the selected local session. A cold builtin shows its local
declaration and whether runtime status is unknown or the plugin is not loaded.
When several local sessions are available, select one with `--session NAME`
before `plugins`. When configurations are ambiguous, run `yinz plugins log plugin_N`
with one of the reported instance IDs and the same session selection.
For a remote session, inspect the runtime with `plugins list --running` or `plugins log`
and the global `--remote` option.
Plain listings and each runtime entry in `plugins log` show the software
that answered the handshake, for example `runner: script version: 2 protocol: 1`.
The corresponding optional JSON fields are `runner_name`, `runner_version`
(strings) and `protocol_version` (number). They appear when the available
copies agree on an accepted Ready. Each string is limited to 256 bytes with
`[elided]` marking omitted text. Plain output escapes control characters.
`plugins log --json` keeps the `runtime` string, `historical` flag and
`output` text and includes a `plugins` array when inspection succeeds.

For long plugin errors, `latest_error` shows up to 8 KiB and marks omitted text with `[elided]`.
`pane` is `true`, `false` for a headless plugin, or `null` while the declaration is unknown, such as during a clone.
Plain output prints it as `pane: yes`, `pane: no (headless)`, or `pane: pending`.
States are `loading`, `awaiting_permission`, `running`, and `failed`. A stop response reports `stopped`.
`running` means the runtime is available. Asynchronous initialization can still be in progress.

The JSON also shows what each plugin has registered. The plain text list does not.

- `subscriptions`: the sorted names of the events the plugin receives, combined across its
  client copies. A data watch adds `PluginDataChanged`.
- `permissions`: the sorted names of its granted permissions. An empty list means none are
  granted. `null` means a builtin, which holds all of them.
- `hooks`: each bound hook point with its plugin's alias or location, as configured. It
  includes hooks whose plugin is not loaded, and never shows the plugin's configuration.
- `key_interceptors`: each attached client's ID with the ID of the plugin that receives its
  unbound keys. It is empty when no plugin intercepts keys, and omitted when the screen did
  not answer within a few seconds.

`subscriptions` and `permissions` belong to each entry in `plugins`, and both can be empty
while a plugin loads or reloads. `hooks` and `key_interceptors` are beside `plugins`, only in
the running list. Yinz reads the plugin values first and the key interceptors from the screen
afterwards, so the two can briefly disagree during a change.

A session started by an older Yinz sends none of these fields. The CLI then prints an empty
`subscriptions` and a `null` `permissions` for every plugin.

If one client’s copy crashes, the plugin can show `failed` while other copies
keep running. In that case, plain listings and log headers label the runner
details with `surviving copies:`. The runner fields in JSON also describe
those copies. Check `latest_error` and the log history for the crash.

Start and reload report scheduling without waiting for a permission decision. Inspect runtime status for later load failures.
A failed identity remains available for inspection and reload, including after its source disappears.

`plugins log TARGET` reports runtime status and labels existing log lines as historical output.
It distinguishes `not loaded` from a loaded plugin with no log lines. Without an available session, runtime status is unknown.

Manifest output, diagnostics and stderr use the configured runner key and
absolute entry, for example `[example:/work/tools/entry.data]`. For `exec`
the entry is the selected `plugin.kdl`. History follows the manifest source.
Builtin log history uses the exact `yinz:` location across runs and configurations.

Check history for handshake failures, including the offered protocol,
the peer software and selection when readable, and captured stderr (first
64 KiB). Exit diagnostics include the wait status when available. A failed
additional client can leave a healthy copy running with the rejection
recorded only in history. Failures during stop or reload stay with the old
source and do not become errors on a successful replacement.

For a plugin directory named `tools` with alias `my-tools` configured as
`location="file:tools"`, these queries share history when they select the
same manifest. The last example assumes that `plugin_10` is that instance.

```sh
yinz plugins log ./tools
yinz plugins log ./tools/plugin.kdl
yinz plugins log file:tools
yinz plugins log my-tools --configuration-json '{"shared":"true"}'
yinz plugins log plugin_10
```

Before changing an alias or symlink from A to B, save A's absolute manifest
path from `location` in `yinz plugins list --running --json`. During reload,
`yinz plugins log plugin_N` shows the numbered build in A's log when queued.
The host records the outcome there after validation. The old plugin can stay `running`
throughout compilation. On retry, `yinz plugins list --running --json`
labels the previous error in `latest_error` while the build is pending.
Success clears that error. A new failure replaces it.

After a successful switch, confirm that the same ID is `running` with B's
`location` and a cleared `latest_error`. The ID now selects B's log.
To see the numbered build progress and outcome, use the saved path with
`yinz plugins log /absolute/path/to/A/plugin.kdl`.

A failed build keeps the old instance serving on reload. The plugin ID
still shows A's log. If one client copy already crashed, the state stays
`failed`. Read `latest_error` for the build failure and use the ID for
the full crash history. Follow the command in the
error to see B's bounded compiler output, fix the problem and retry by ID.
Use the configuration that matches your instance if the name is ambiguous.
A session returns the selected instance's recorded location. Use its ID
after an alias or symlink moves. An ID without session metadata returns no
lines. The configuration selects an instance. Historical lines for its
location can span multiple runs and configurations.

Without a matching instance, the CLI uses the configuration it can find
now. The host log call uses the current session configuration. Relative
paths start at the CLI working directory or the calling plugin's working
directory. For relative manifests, lookup tries the declaration, then the
user plugin directory, then the selected site plugin directory, if any.
An explicit `user_plugin_dir` disables site fallback. Offline lookup cannot
recover an earlier site selection and can fail if the manifest disappeared.

Each relative spelling resolves independently. If `./tools` exists but
has no `plugin.kdl`, both `./tools` and `file:tools` stop there and report
the missing manifest. The full relative path `./tools/plugin.kdl` can
still find another installation in the user plugin directory. To check
only the local copy, use an absolute path.

```sh
yinz plugins log "$PWD/tools/plugin.kdl"
```

### Show what a key does

`plugins keys` prints the effective keybindings and who bound each one, as one JSON object.
Give a key to see only that key, in every mode. Use the spelling from the configuration, and
quote a key that has a modifier:

```sh
yinz plugins keys
yinz plugins keys "Ctrl y"
```

```json
{"client":2,"keys":[{"mode":"normal","key":"Ctrl y","actions":["Copy"],"plugin":null}]}
```

- `client`: the attached client that the bindings belong to, since clients can have different
  ones. It is the client that last pressed a key, or the one with the lowest ID if that client
  has left. `null` means that no client is attached. The bindings are then those of the session.
- `keys`: the bindings, sorted by mode and key.
- `actions`: what the key does, in order. An empty list still takes the key.
- `plugin`: the ID of the plugin whose default binding is in effect. `null` means that the
  configuration bound the key, including changes made in the session. The configuration wins over
  plugin defaults. If several plugins bind a key by default, the lowest plugin ID wins.

A key that no mode binds prints an empty `keys` list and exits with zero, so an agent can use the
command to find a free key. An invalid key, or a session that does not answer, prints an error on
stderr and exits nonzero. A session started by an older Yinz does not know this request. After
30 seconds the error says that the session may need an update.

The command shows configured bindings only. The command palette, key interception and key
passthrough can still take a key first. `key_interceptors` in `plugins list --running --json`
shows which plugins receive unbound keys. A plugin that is still loading may not have registered
its default keys yet.

Actions are shown as configured, with two differences. `NewTab` and `OverrideLayout` are shown
without their swap layouts. An action that JSON cannot represent, such as one with a path that is
not UTF-8, is shown as its name with an `error` text. Its key is still bound.

Actions can include plugin configuration values from your bindings. Check the output for secrets
before you share it.

### Recover a retired pane

If an oversized render retires a pane, check `yinz plugins list --running --json`
and `yinz plugins log plugin_10` with the affected ID. Identify which limit
was exceeded before reloading.

- **Public v1 runners** have separate capture limits of 16 MiB for `output`
  and 4 MiB for `diagnostics`. Reduce writes to the affected port. The
  returned `Frame` text counts against neither capture limit. The entire
  `Finished` JSON payload, including the frame, both captures and all other
  fields, must fit in 96 MiB after JSON escaping. If that payload is too
  large, shorten the frame or reduce the captures.

Rebuild and restage any prebuilt executable. For a retained failed record,
use `yinz plugins reload plugin_10` to replace the retired process. Check
status again for `running`, a cleared error and visible output. Historical
log entries may remain. If the identity is gone, launch the pane again by
its original location.

## Named commands

A plugin can register names for the things it can do. A user can then bind a key to
a name without knowing which plugin provides it.

`SetCommands` takes a list of `{ name, description }` and replaces every command the
calling instance has registered. An empty list removes them all. It returns `Unit` and
needs no permission. With the Rust SDK:

```rust
h.command(PluginCommand::SetCommands(vec![CommandInfo {
    name: "pr.open".into(),
    description: "Opens the current pull request. Payload: {}".into(),
}]))?;
```

`CommandInfo` is in `yinz_plugin_sdk::types::plugin_commands`.

- A name is at most 64 bytes. It has two or more parts joined by dots, and each part
  uses lowercase letters, digits, `_` or `-`.
- A description is plain text of at most 1 KiB. State the expected payload in it.
  Newlines and tabs are allowed; other control characters are refused.
- A plugin can register at most 64 commands, and each name once.
- The plugin must be configured with `shared true` and its runner must support `pipe`.
  Background workers cannot register commands.
- A name belongs to one plugin instance at a time. Registering a name that another
  instance owns is refused with an error that gives the name and the owner's
  `plugin_N` ID.

If a call is refused, the instance keeps the commands it had.

Bind a key to a command with `MessagePlugin` and no plugin URL:

```kdl
keybinds {
    normal {
        bind "Alt p" { MessagePlugin { name "pr.open"; payload "{}"; }; }
    }
}
```

A pipe message without a destination goes only to the plugin that registered its name,
as a private message. This applies to keys, to `yinz pipe --name pr.open -- '{}'` and to
`MessageToPlugin`. For a key, the plugin acts for the client that pressed it. A name that
nobody registered goes to every plugin, so a key bound to a name that no plugin handles
does nothing and shows no error. A message with a plugin URL or ID goes to that plugin,
even if another plugin registered the name.

Yinz removes an instance's commands when it disposes of the instance: on unload, reload
or a crash. A reloaded plugin must register its commands again, normally in `load`.

`yinz plugins list --running --json` shows each plugin's commands in its `commands`
field. The plain text list does not show them.

### Call a command and read its reply

```sh
yinz plugins call pr.open '{}'
```

This sends the payload to the plugin that registered the name, waits for its reply, prints
the text and a newline, and exits with status 0. The payload is optional. Otherwise it
prints the reason to stderr and exits with a nonzero status:

| Error | Meaning |
|---|---|
| `not_found` | No running plugin has registered the name. A session started by an older Yinz lists no commands. |
| `failed` | The plugin answered with an error. |
| `stopped` | The plugin became unavailable, crashed, reloaded or unloaded. The outcome is unknown. |
| `the command gave no reply` | The plugin released the pipe without answering. |
| `no reply within 30 seconds` | The outcome is unknown. The plugin is not cancelled and can still finish. |

Yinz never retries a call. The plugin acts for the attached client that last pressed a key,
as other CLI actions do. With no attached client, it acts for the client that owns its instance.

A message that expects a reply has `call` set. Answer it with `ReplyToCall`, which needs no
permission:

```rust
use yinz_plugin_sdk::types::data::{PipeMessage, PluginCommand};
use yinz_plugin_sdk::types::plugin_commands::CommandInfo;
use yinz_plugin_sdk::{Capabilities, Host, Plugin};

struct Requests;

impl Plugin for Requests {
    const CAPABILITIES: Capabilities = Capabilities {
        pipe: true,
        ..Capabilities::NONE
    };

    fn load(&mut self, _: std::collections::BTreeMap<String, String>, host: &mut Host<'_>) {
        let commands = vec![CommandInfo {
            name: "pr.open".into(),
            description: "Opens a pull request. Payload: its number".into(),
        }];
        if let Err(error) = host.command(PluginCommand::SetCommands(commands)) {
            eprintln!("cannot register commands: {error}");
        }
    }

    fn pipe(&mut self, message: PipeMessage, host: &mut Host<'_>) -> bool {
        if let Some(call) = message.call {
            let result = match message.payload.as_deref().map(str::parse::<u32>) {
                Some(Ok(number)) => Ok(format!("opened #{number}")),
                _ => Err("the payload must be a number".to_owned()),
            };
            if let Err(error) = host.command(PluginCommand::ReplyToCall { call, result }) {
                eprintln!("cannot reply: {error}");
            }
        }
        false
    }
}
```

The reply can also come from a later event: keep the `call` value, return from `pipe`, and
send `ReplyToCall` when the work is done. Only the instance that received the call can
answer it, and only once. Yinz logs and ignores any other reply.

`yinz pipe --name pr.open -- '{}'` is a call too. It prints the reply and waits for it without
a time limit, so a plugin must answer every message that has `call`. When `yinz pipe` reads
stdin, each line is a call and the end of input is a message without `call`. Messages from
keys and from `MessageToPlugin` never have `call`.

### Run a host command from the CLI

The builtin `host-command` registers `yinz.host`, which runs one host command for a CLI
caller. It is not started with the session:

```sh
yinz plugins start host-command
yinz plugins call yinz.host '{"GetPaneInfo":{"Terminal":1}}'
yinz plugins call yinz.host '{"RenameTerminalPane":[1,"build"]}'
```

Start it by the alias `host-command`, which sets `shared true`. The bare location
`yinz:host-command` does not, so that instance cannot register `yinz.host`: the start succeeds,
but the instance logs the reason and stops, and calls report `not_found`. Start the alias then.

The payload is one `PluginCommand` as JSON, and the output is the bare JSON reply. The schema
is the source for both shapes: print it with `yinz plugins docs schema` and look up
`PluginCommand` for commands and `CommandReplies` for replies.

- A command without an explicit target acts for the attached client that last pressed a key,
  or for the client that owns the plugin's instance when none is attached. Prefer commands
  that name a pane or tab ID.
- Use absolute paths. A relative path does not start from the caller's directory.
- For a command without data, `null` means that Yinz accepted it, not that it took effect.
  Query the state to confirm. `GetPaneInfo` also returns `null`, for a missing pane or when
  the screen is slow to answer.
- The `click` message of a `Notify` has no effect, because it would go to `host-command`.

`yinz.host` refuses these commands and says why:

| Refused | Reason |
|---|---|
| Commands that need no permission, such as `Subscribe`, `SetTimeout` and `GetYinzVersion` | They concern only the plugin that sends them. |
| Commands that need `InterceptInput` | They would take over the user's input for `host-command`. |
| Registrations, such as providers, default keybindings, highlights, close guards and data watches | `host-command` would own them. |
| Commands that answer by a later event, such as `RunCommand`, `WebRequest`, `ListClients` and `CallCommand` | The call has ended by then. Use the shell or the matching `yinz` command. |
| `RunAction` | Its result also arrives by event. `yinz action` runs actions from the CLI. |
| `ExecCmd` | It reports success even if nothing runs. Use the shell. |
| Commands that open a pane near or in place of the plugin | `host-command` has no pane. |
| `GrantPluginPermissions` | The user answers permission prompts. |

Each call adds one line to the plugin log when it ends, with the command name and the calling
pane but no arguments. Read it with `yinz plugins log host-command`.

Only the CLI can call `yinz.host`. A builtin holds every permission, so a call from another
plugin is refused. A plugin with `RunActionsAsUser` can still reach it by running a `CliPipe`
action. That gives it nothing new, because the same permission lets it run a shell command.

### Call a command from another plugin

`CallCommand { id, name, payload }` calls a command as a plugin. It needs the
`MessageAndLaunchOtherPlugins` permission and returns `Unit` at once. Choose any `id` of at
most 1 KiB to match the result; two plugins can use the same one. `payload` is optional text.

The result arrives later as `CustomMessage("command-result", json)`, so subscribe to
`CustomMessage` first. The JSON is `{ "id", "result" }`:

| `result` | Meaning |
|---|---|
| `{ "Ok": text }` | The provider's reply. |
| `{ "Err": { "kind": "not_found", "message" } }` | No running plugin has registered the name. A call made while the provider reloads can also end this way. |
| `{ "Err": { "kind": "failed", "message" } }` | The provider answered with an error, or its reply was too large to deliver. |
| `{ "Err": { "kind": "stopped", "message" } }` | The provider became unavailable, crashed, reloaded or unloaded. If it had already received the call, the message says that the outcome is unknown. |

- If `CallCommand` itself returns an error, for example without the permission, no result
  follows. An accepted call gives at most one result.
- A running provider that never answers gives no result. Set a limit with `SetTimeout`
  (`host.sleep` in the Rust SDK) and ignore a result that comes later. Yinz does not cancel or
  retry a call.
- The provider gets a message with `call` and the source `Plugin(caller)`, and answers it with
  `ReplyToCall` as it answers the CLI. It acts for the client that the caller was acting for,
  or for the client that owns its instance if that client has disconnected.
- A plugin can call its own commands. The call is delivered after the current hook returns, so
  never wait for a result inside a hook.
- If the caller reloads or unloads, its result is dropped. The new instance never receives it.
- A payload or result must fit in one 96 MiB frame after JSON escaping, with 1 MiB left for the
  rest of the message. A larger payload is refused. A larger reply is reported as `failed`.

The [example](../yinz-plugin-sdk/src/unit/consumer/examples/command_call.rs) has a provider
and a caller with a time limit.

## Answer a permission request

### Manifest plugins

Yinz grants only the permissions listed in `plugin.kdl` at load time. It answers
requests privately without a dialog or a change to `permissions.kdl`. If a request
includes any undeclared permission, Yinz denies the whole request and keeps the
original grants. Review what the plugin needs before editing its `permissions`
declaration, for example `permissions "ReadApplicationState"`. Then reload the
plugin with `yinz plugins reload file:tools` using your plugin's location.

## Apply background configuration

`load_plugins` is session-wide. Apply changes with the existing reconfiguration command:

```sh
yinz action reconfigure --kdl 'load_plugins { "file:/absolute/path/palette/plugin.kdl" { shared true; }; }'
yinz action reconfigure --kdl 'load_plugins clear-defaults=true {}'
```

Omitting `load_plugins` preserves the current set. An ordinary block adds entries. `clear-defaults=true` replaces the set.
Added identities start. Unchanged identities keep running. Removed configuration-owned identities stop.
Removing an entry preserves an independently launched or host-required instance.
A different configuration creates a different identity.

An explicitly stopped entry stays stopped across identical reconfiguration.
Explicit start or removal and re-addition of the entry starts it again.
Use `--write` to persist through the managed configuration fragment. Parsing, resolution, and persistence failures return a nonzero status.
Scheduled changes report IDs. Runtime status reports asynchronous load failures.

Source edits do not trigger reload automatically. Run `plugins reload TARGET` after editing.

## Inspect launch provenance

`GetPluginInfo(null)` returns `{pluginId, background, pane}` for the calling instance, including during `load()`.
`pane` is `true` or `false`, or `null` while a repository plugin is still resolving.
`GetPluginInfo(id)` returns the same information for another instance, or `null` if it no longer exists.
Inspection of another instance requires `ReadApplicationState`.

The background flag records how the host launched the plugin. Hide, show, reload, and client attachment do not change it.
Finder openers deliver to an existing background destination without a focus command.
Existing pane readers still receive focus, including suppressed readers. A missing reader opens as a
floating pane only if it declares one; otherwise it receives the message headless.
Explicit show and focus commands remain available to background plugins that declare a pane.

## Management palette and forms

The shared `yinz:session-palette`, `yinz:layout-palette`, `yinz:plugin-palette`,
and `yinz:configuration-palette` background plugins supply management commands by default.
`load_plugins clear-defaults=true` removes them unless the block explicitly loads them.
The Session Manager, Layout Manager, and Plugin Manager windows have been removed.
Their default shortcuts (`Ctrl o`, then `w`, `l`, or `p`) now open the command palette.
Replace custom bindings that launch these managers with `ToggleCommandPalette`.
Remove their entries from custom plugin aliases and layouts.
The `welcome` layout now opens a normal terminal layout with access to the palette.

Use **Switch session…** for running or saved local sessions. In the terminal client and in native
windows, the list also has the running sessions of remembered SSH hosts. See
[Native terminal](native-terminal.md#configuration-and-input). Selecting a saved session resurrects it.
In `yinz terminal`, **Ctrl+Shift+B** toggles a bookmark for the current session. The list shows
[available bookmarks](native-terminal.md#session-bookmarks-and-switching) first in number order.
**Manage session bookmarks…** shows all nine slots. Choose one to assign or change its
session, move it to another number, swap it with another bookmark or remove it. Choosing
a session here keeps you in the current session. Offline shortcuts can be moved or removed.
**Remove bookmark…** lists every saved shortcut, even for offline hosts.
Choose a bookmark and confirm to free its number. The session keeps running.
**Find tab…** and **Find pane…** search all running sessions on the current server.
Before leaving for a tab or pane in another session, Yinz asks that session whether it is still open.
If it has closed, or another tab has taken its ID, the palette stays open and asks you to select again.
A running session from a Yinz build without this check cannot confirm a tab or pane. Use **Switch session…** for it.
**New session…** accepts an optional name. **Configure…** adds layout selection and a directory field.
Without a selected layout, the session gets your `default_layout`, even if you started Yinz with `--layout` or
`--new-session-with-layout`.
**New remote session…** lets you select a remembered SSH host and enter an optional name.
In **Switch session…**, you can also select a host that reports **no live sessions** to open
the same form. [Remote creation](REMOTE_SESSIONS.md) requires an unused name on that host.
Kill, deletion, and disconnection commands require confirmation. Cancel has initial focus.
Use Page Up and Page Down to read all confirmation details.

The `OpenSessions` action opens the palette directly at the **Switch session** list. It has no
default key. Run `yinz action open-sessions` or bind a key to the action.

```kdl
keybinds {
    shared {
        bind "Ctrl Alt s" { OpenSessions; }
    }
}
```

The command opens the list in the last active window if it still shows the session.
Otherwise it uses the longest-attached window showing that session. If none is showing it,
return to its bookmark or attach to the session and retry the command.
A click on the host name in the tab bar or the compact bar runs the action too, for the client that
clicked.

The list comes from `yinz:session-palette`. While that plugin starts, the palette shows **Loading…**.
If the plugin has not registered after ten seconds, or the list cannot open, the palette says why.
A plugin that registers later still opens the list. Text typed while the list loads searches it.
Escape closes the palette. Using the action over an open palette replaces what it shows with a new
list. If the plugin is reloaded or unloaded while its list is open, the palette shows its commands
and a message. Use the action again to reopen the list.

Use **Layouts…** to search layouts, inspect metadata or diagnostics, open tabs,
apply a layout, or edit, rename, and delete custom layouts.
The apply form selects the target tabs and which existing panes to retain.
**Save session as layout…** captures all tabs or the current tab.
**Import layout…** accepts KDL and shows a preview before saving.

Use **Plugins…** to inspect each plugin's location, tab, and configuration.
You can reload or close a plugin from its actions or the corresponding root commands, and focus one that has a pane.
**Load plugin…** accepts a URL, alias, or file and supports foreground or background placement.
Foreground opens a pane only for plugins that declare one.
Use **Edit configuration…** to add, change, or remove configuration entries before loading.

Use **Configuration…** to change any setting while Yinz runs. The first page groups settings by
topic, such as **Keyboard**, **Window text** and **Web access**. Type to search all of them by name
or explanation, and key bindings also by their key. Each row shows the current value and who
set it: **Default**, **Saved** (your files) or **Session**. **Session** also stands for values from
start options, such as `yinz options --theme dracula`, and from `yinz action reconfigure`. On a
narrow screen the explanation of the highlighted row is below the list.

A setting's page explains it and shows its default, the saved value and the value in this session.

- **Apply to this session** changes every client until the session ends. It writes no file.
- **Save permanently** writes `config.d/yinz-managed.kdl` in the configuration directory and leaves
  your own files alone. Settings that a running session does not read offer only this button. The page
  says when they apply.
- The first choice, **Default (…)**, or an empty field removes the value.
- **Undo session change** goes back to the saved value. **Forget saved change** removes what the
  palette saved, so that your own file decides again.

Key bindings, environment variables, hooks, the context menu, plugin lists, plugin runners and theme
colors have pages of their own with the same buttons. **Advanced editor…** in a section edits every
value it can hold. Its changes stay in a draft, also when you close the palette, until you choose
**Review changes…** or **Discard changes…**. Reloading the configuration plugin or ending the session
drops the draft.

An entry that you remove there, such as a key binding or a variable, stays below the others as
**Removed**, and a search on the first page finds it too. Open it and choose **Restore** to bring it
back. If you gave a key binding, plugin or runner a new key or name, **Undo session change** or
**Forget saved change** also brings the old one back if it is certain which one that was. Otherwise,
and always for environment variables, the message names what is still removed.

A background plugin can be in its list several times with different options. Each of these entries has
the same buttons and its own **Removed** row, which shows the options. An entry that you add does not
take the place of one that you removed. The configuration does not say which entry a change was made
to, so the palette remembers that until the session ends or the configuration plugin is reloaded.
After that, the entry from before the change is in the list as **Removed**. Taking back the change
then removes the changed entry, and the message names the earlier entries that you can restore.

If a plugin is in the list several times, saving one of its entries also gives the session the saved
list. An entry that you removed only from the session then comes back. The question before the save
shows what the session has now and what it has afterwards.

**Undo session changes…** and **Forget saved changes…** take back all changes to a section. The
question before them names the entries that this deletes, what still uses them, and what comes back
or changes. Forgetting the saved changes to a section also drops the changes of the session there.
The two buttons of one entry ask the same way before they delete a plugin that something still uses.

An unchanged page writes nothing. **Save session changes…** in a section saves what you tried in the
session. You can also save one entry from its page. If it got its key or name in the session, this
removes the old one from the saved configuration too. Saving **Theme**, **Dark theme** or **Light
theme** with a theme that only the session has saves that theme and its colors as well.

If a change would also replace, remove or reorder something else, the palette names it and asks
first. It also asks if someone else changed the same value after you opened the page. Other changes
made meanwhile are kept. A setting that another file in the configuration directory overrides cannot
be saved from the palette. For a section, the message after the save names what another file still
decides.

A value that a session cannot use is refused with the reason, such as a **Shell**, **Editor** or
**Copy command** program that is not there, or a **Starting folder**, **Layouts folder** or **Plugins
folder** that is not there. Write these folders as full paths: `~` is not expanded.

See [WEB.md](WEB.md) for the builtin web app and custom sites.

## Rust clock

On Linux or macOS, try the pane in `example-plugins/rust-clock`. This workspace
member uses the SDK at `../../yinz-plugin-sdk` with the `ui` feature. Its manifest
requires `render` and grants `RunCommands` for a fixed `/usr/bin/true` probe. The pane shows the
plugin ID from a typed reply and displays `Probe ok` when the matching command
result arrives.

From the repository root in a Yinz session, build and stage the example.
The manifest shows the Cargo build command. Cargo places the binary in the
workspace target directory, while `./rust-clock` must be inside the manifest
directory. Copy both files together before launching. The build command runs
again on launch and reload but does not copy the binary. Keep the stage under
the workspace so Cargo can find the package. The compatibility flag
`--skip-plugin-cache` has no effect.

```sh
stage="$PWD/target/clock-pane"
cargo build -p rust-clock &&
    mkdir -p "$stage" &&
    cp example-plugins/rust-clock/plugin.kdl "$stage/" &&
    cp target/debug/rust-clock "$stage/rust-clock.new" &&
    mv "$stage/rust-clock.new" "$stage/rust-clock" &&
    yinz action launch-or-focus-plugin "file:$stage"
```

Press `x` in the pane to start a one-second timer. After edits, repeat the block
above with the following command in place of the last line. Keep the `&&` after
`mv` so the clock reloads only after the build and staging succeed. Reloading
starts a fresh runner and resets the count.

```sh
yinz plugins reload "file:$stage"
```

Stop the clock when finished.

```sh
yinz plugins stop "file:$stage"
```

Run the SDK tests and the whole-app test from the repository root. The latter
uses a private copy of the prebuilt executable and omits the build declaration
in its temporary manifest.

```sh
cargo x test -p rust-clock
cargo x integration-test -E 'test(rust_clock_manifest_session)' -j 16
```

`yinz plugins docs guide` includes all four files.

## Rust manifest examples

The [examples package](../example-plugins/rust-plugin-examples) builds eight
independent programs on Linux and macOS. Each uses the public SDK and the
ordinary v1 exec runner. To try the form from the repository root, run

    cargo build --locked -p rust-plugin-examples --bins
    name=forms
    stage=$(mktemp -d)
    cp -R "example-plugins/rust-plugin-examples/$name/." "$stage/"
    cp "target/debug/$name" "$stage/"
    yinz plugin --floating -- "file:$stage"

Use a fresh stage for each name. Keep the binary beside its manifest and keep
the custom web example's static directory intact. The clock demonstrates
command grants. The form uses Markdown and keyboard input. Load
`palette-table`, `marker-project`, `busy-agent-guard` and `agent-stack` as shared
background plugins. Bind `notification-policy` to the notification hook, `agent-waiting` to
agent_waiting, or `custom-web` to the web plugin setting. Use the absolute staged
file URL.

`busy-agent-guard` has no pane. While the agent in a terminal pane is busy, it
refuses requests to close that pane with `Agent is still working`. It withdraws
the guard when the agent is idle, waiting, exited or gone. It sees only agents
whose state the session knows. Nothing loads it by default. Stage it as above with
`name=busy-agent-guard`, but replace the last line with

    yinz plugins start "file:$stage" --configuration-json '{"shared":"true"}'

To load it with each session, copy the stage to a permanent directory and add
that directory to the configuration:

```kdl
load_plugins {
    "file:/absolute/path/busy-agent-guard" { shared true; }
}
```

`yinz plugins log "file:$stage"` shows each guard it sets and withdraws. Stop the
plugin to remove all its guards:

    yinz plugins stop "file:$stage"

Claude reports nothing when Esc interrupts a turn. Its state stays busy and its pane
stays guarded until its next report. To close that pane and keep the other guards,
exit Claude first. To keep Claude running, inspect the pane, clear any draft and
reset its state to idle:

    yinz agent recover terminal_7 --conversation ID --confirm-empty --interrupted

`yinz agent status terminal_7` shows the conversation ID. Follow the
[recovery steps](AGENT_CLI.md#unconfirmed-and-held-submissions) before confirming.

[Guard a pane against closing](PLUGIN_SDK.md#guard-a-pane-against-closing) lists
what a guard does not cover, such as quitting the session.

`agent-stack` has no pane either. It is a small window manager built on
[`ArrangePanes`](PLUGIN_PROTOCOL.md#arranging-a-tabs-panes). In each tab it puts panes
without an agent in a column on the left two thirds and stacks the agent panes on the
right third. It leaves a tab alone when it has only one of the two kinds. Stage,
start, log and stop it with the same commands as `busy-agent-guard`, using
`name=agent-stack`. Start it with `shared` set to true, so that several clients share
one instance.

It arranges a tab again only when a pane opens, closes, or gains or loses an agent.
Until then a manual resize or a new pane order stays. While the host refuses an
arrangement, for example because a pane is fullscreen, the tab stays as it is. The
plugin logs the refusal and tries again on the next pane update.

`PaneInfo` does not identify every pane that an arrangement must name or leave out.
The host therefore refuses every arrangement of a tab that has a hidden member of a
floating stack list or a selectable borderless plugin pane.

Review the executable before running it. A native plugin can access your files
as your user. Manifest permissions govern host calls only. Declare the pane and
worker roster in the manifest and subscribe during load. Grants are fixed for
that generation. To change them, edit the staged manifest and use
`yinz plugins reload "file:$stage"` in the session. Keep the same URL.
Run `cargo x test -p rust-plugin-examples` for the Harness examples.
