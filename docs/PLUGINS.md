# Plugin lifecycle and permissions

Choose a Steel source file or a [manifest](#file-locations-and-manifests).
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
    "file:/path/to/plugin.scm" label="Custom"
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

## Steel Scheme

Scheme sources use `.scm`, `.ss`, or `.sld`.
Yinz ships both Steel plugins and Rust SDK builtins. The `yinz:tab-bar` row, the shared
`yinz:quit-confirmation` pane, the `yinz:agent-exit` view over an exited agent,
the `yinz:multiple-select` pane-group overlay, the `yinz:new-agent` launcher, the
`yinz:strider` file browser, the `yinz:configuration` pane, the background
`yinz:session-palette`, `yinz:layout-palette`,
`yinz:plugin-palette` and `yinz:configuration-palette` providers and the headless
`yinz:agent-policy`, `yinz:link`, `yinz:file-finder`, `yinz:project-store` and
`yinz:web` plugins run in the bundled Rust runner. See [plugin testing](PLUGIN_TESTING.md)
for Rust Harness unit tests and real sessions with installed plugins.

Read [the SDK reference](PLUGIN_SDK.md) for values, host commands, asynchronous
work, workers, data, and terminal UI. Read [the test API](PLUGIN_TESTING.md) for
unit tests and disposable-session tests.

[Plugin runners and protocol v1](PLUGIN_RUNNERS.md#runners) describes how to
register external commands for manifest plugins.

Save this source as `hello.scm`:

```scheme
(yinz-declare-pane)

(define (load configuration)
  (yinz-command (hash "SetSelectable" #f)))

(define (render rows columns)
  "Hello from Steel")
```

Open the plugin with `yinz plugin -- file:/absolute/path/hello.scm`.
Scheme plugins use the host command dispatcher and permission checks.
Use `yinz-command` with the serialized command name or a hash that maps the command name to its arguments.
Objects use string-keyed hashes. Ordinary arrays use lists; typed binary fields use
bytevectors. JSON null uses the symbol `'json-null`.

The optional callbacks are `load`, `update`, `render`, `pipe`, and `unload`.
`update` and `pipe` return a boolean that requests a render.
`render` receives the pane dimensions and returns text, or writes text with `display`.
Only a plugin that declares a pane is rendered.
The SDK supports Unicode regex search, common Scheme forms, immutable structs,
and bounded string builders. See the SDK reference for signatures and limits.
Use `yinz-plugin-location` and `yinz-plugin-resolve` for confined source identity.
Use `yinz-cell-pixel-size` and `CellPixelSizeChanged` for the acting client's reported geometry.
PNG input accepts 8 MiB and render output accepts 16 MiB, including printed and returned text.
Raw filesystem, process, and network APIs are unavailable. Access host resources through permission-checked commands.
Use `require` and `provide` for modules. Imports must name a relative `.scm`, `.ss`, or `.sld`
file inside the entrypoint directory. Repository plugins can import from their repository root.
Symlinks cannot escape that root. Steel builtins import only from the installed `plugins/builtins/` tree in the selected Yinz data directory.
`only-in` and `prefix-in` select and rename imports.

Named workers have separate state and process messages in order:

```scheme
(yinz-register-workers
  (hash "counter"
    (lambda (name payload)
      (yinz-post-plugin "result" payload))))

(define (load configuration)
  (yinz-command (hash "Subscribe" '("CustomMessage")))
  (yinz-post-worker "counter" "count" "one"))
```

The parent receives worker replies as `CustomMessage` events. Workers can receive host replies
through an optional `worker-update` callback. Reload cancels and joins the old workers before
the replacement starts.

Use `yinz-then` and `yinz-catch` to handle deferred results. `yinz-run-command`,
`yinz-wait-for-permissions`, `yinz-wait-for-event`, and `yinz-sleep` return deferred values.
Sleep durations use milliseconds. A callback can return a deferred value; its continuation
keeps the client that started the operation. A worker finishes that value before it starts
the next message. Reload cancels pending operations from the old instance.

Check Scheme source with `yinz plugins check ./hello.scm`. Checks compile the entrypoint and its
confined imports without running plugin callbacks or module initializers. Literal permission
requests appear in the report. Computed requests require a runtime permission answer.
The report prints the pane declaration: `always`, `unless KEY=VALUE`, or `none`.
It warns when an undeclared plugin defines `render` or sends a command that needs its own
pane, and when a declaration is not a top-level form of the entrypoint.
A successful check does not prove that every callback executes successfully.
Run unit tests and disposable-session tests to exercise callback behavior.
Use an explicit Scheme extension with `plugins write`. Checked writes keep a backup before
replacing a file. Formatting parses only the named file, without loading its imports.
It adjusts indentation and preserves comments, strings, and line breaks.

Put unit tests in an adjacent `hello.test.scm` file:

```scheme
(test "renders a greeting"
  (lambda ()
    (test-load-plugin "./hello.scm")
    (assert (string-contains? (test-render) "Hello from Steel"))))
```

Run them with `yinz plugins test --file ./hello.test.scm`. Test files can import confined
Scheme modules. `test-load-plugin` creates a separate mocked plugin instance. Supply a hash
with `"configuration"` and `"replies"` as its optional second argument. Unstubbed host
operations fail, except basic subscription, timer, cursor, selection, and picker commands.
Use `test-stub` to set a reply, `test-event` or `test-pipe` to deliver input, and
`test-advance` to advance the plugin's frozen clock in milliseconds. `test-commands`,
`test-logs`, and `test-renders` return captured history.

Name real session tests `hello.integration.test.scm`. `test-session` sends an operation
and an optional argument to a disposable session. For example, call `(test-session "start")`,
then `(test-session "load" (hash "path" "./hello.scm"))`, then
`(test-wait-for-text "Hello from Steel")`. The load follows the plugin's pane declaration.
Declare required grants in the test's options:
`(test "name" (hash "grants" '("RunCommands")) (lambda () ...))`.
Each test has a fresh worker and a deadline. The runner closes its disposable session after
the test, including when the test fails.

## Panes are declared

For a manifest plugin, put one of these declarations in `plugin.kdl`.

- `pane` always gives the plugin a pane.
- `pane unless="view" value="headless"` gives it a pane unless the load configuration
  sets `view` to exactly `headless`.

Omit `pane` to run headless. The runner must support `render` whenever the
declaration gives the plugin a pane. Reload after editing the manifest.

For a Steel plugin, use one literal top-level form in the Scheme entrypoint.

```scheme
(yinz-declare-pane)
(yinz-declare-pane-unless "duplicate_focused" "true")
```

The second form declares a pane unless the load configuration maps the key to exactly that value.
Use one form, once. See the [SDK reference](PLUGIN_SDK.md#pane-declaration) for the rules.

An ordinary open of a plugin without a declaration runs it headless. It has no pane record
and is absent from `ListPanes`, `PaneUpdate`, the floating layer, and saved layouts. It never receives
`render`, `Resize`, or `PluginTick`. It still receives subscribed events, supported pipes, plugin
requests, and hooks. Headless Steel plugins can still prompt for permissions.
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
yinz plugins start ./palette.scm
yinz plugins list --running --json
yinz plugins reload ./palette.scm
yinz plugins log ./palette.scm
yinz plugins stop plugin_10
```

Use `--session NAME` before `plugins` to select a session. These commands work without the Agent plugin.
Plain `plugins list` includes Scheme files and `plugin.kdl` in sorted `files`.
Each item in `manifests` has a path and either its declared runner or a parse diagnostic.
The `builtins` array lists the executable's registered `location` and `runner_kind`
(`steel` or `sdk`). Without a configured managed directory, `directory`
is null and both source arrays are empty.

Use `plugins check TAG` to verify an SDK builtin's factory registration and see
its declared pane. JSON includes a `builtin` object with the same fields as the
catalog. This check works offline. `--handshake` requires a manifest.
To check a Steel builtin's source, pass its installed Scheme path with `--file`.
SDK builtins have no Scheme source for `edit`, `write`, `format`, or unit tests.
Bare SDK tags report no installed tests. Run the
[per-plugin Rust checks](PLUGIN_TESTING.md#installed-builtin-coverage) from a source checkout.
Use `--file ./TAG.scm` for a managed Scheme namesake.

### Check a manifest

```sh
yinz plugins check panel
yinz plugins check --file ./panel/plugin.kdl --json
```

For offline `plugins check`, the bare managed name `panel` selects
`panel/plugin.kdl` before `panel.scm`. Use an explicit `.scm`, `.ss` or `.sld`
suffix to check Scheme. Without a configured alias, a fresh `plugins start panel`
looks for `panel.scm`, even if you just checked the manifest.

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

`format`, `write`, `edit` and `test --kind unit` work on Scheme. For a manifest
plugin, edit the sources directly and use the runner's formatter and unit tests.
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
Use a `yinz:` URL for the builtin or a suffixed filename such as `TAG.scm`, an
explicit file path or URL, or a file alias for a managed namesake.
An identity consists of the normalized location and its configuration. File URLs, relative paths, percent encoding, and symlinks resolve to the same location.

For `plugins start` without `--configuration-json`, selection uses a unique existing identity first, then a unique `load_plugins` declaration, then alias defaults or empty configuration.
For launch selection the CLI includes declarations freshly read from disk. A new declaration can supply `shared true` before reconfiguration.
If more than one configuration matches, the command fails and lists the candidates. Select an exact configuration with:

```sh
yinz plugins reload ./palette.scm --configuration-json '{"shared":"true"}' --json
```

The JSON object uses string values. `{}` selects empty configuration explicitly.
A shared plugin has one session runtime. A per-client plugin has one runtime for each interactive client.
Lifecycle operations apply to the selected identity across the session.

## Read runtime status

Use `plugins list --running --json` to inspect locations, configurations, background placement, panes, sharing, client copies, pending permissions, and errors.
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
Steel keeps its `[steel:<path>]` tags and legacy bare-name lookup.
Builtin log history uses the exact `yinz:` location across runs and configurations.
A managed Scheme file whose stem is a builtin tag uses its exact file marker,
so its CLI history omits unmarked legacy lines.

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

After you delete `keys.scm` from the working directory, `yinz plugins log ./keys.scm`
still shows the deleted script's history if the fallback search finds
nothing or finds a regular Scheme file first. If the first match is a
directory named `keys.scm`, the same query shows the history for
`keys.scm/plugin.kdl` or reports an error if the manifest is missing.
From the directory that held the script, use its absolute path to skip
the fallback search and read the deleted script's history.

```sh
yinz plugins log "$PWD/keys.scm"
```

Steel startup and call failures and worker disposal can leave historical
`[stderr]` lines under the owning source. Each line includes the Steel path,
`[generation=N]` and, for named workers, `[worker="NAME"]`. Use the same
`plugins log TARGET` lookup after a reload or a failed start. The host keeps
the first 64 KiB of ordinary stderr per process. It escapes lone carriage
returns and displays invalid or split UTF-8 as `�`.

### Recover a retired pane

If an oversized render retires a pane, check `yinz plugins list --running --json`
and `yinz plugins log plugin_10` with the affected ID. Identify which limit
was exceeded before reloading.

- **Steel** combines text printed during `render` with the returned text.
  Keep their total within 16 MiB, for example by drawing only visible rows.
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

## Answer a permission request

### Manifest plugins

Yinz grants only the permissions listed in `plugin.kdl` at load time. It answers
requests privately without a dialog or a change to `permissions.kdl`. If a request
includes any undeclared permission, Yinz denies the whole request and keeps the
original grants. Review what the plugin needs before editing its `permissions`
declaration, for example `permissions "ReadApplicationState"`. Then reload the
plugin with `yinz plugins reload file:tools` using your plugin's location.

### Steel plugins

Steel requests that need your decision open a host-owned modal above the current tab,
including requests from headless Steel plugins.
The modal does not reveal a plugin pane or change the underlying focus, geometry, or input mode.
It closes an open command palette or context menu. Other clients remain usable.

Deny is selected initially. Up selects Deny, and Down selects Allow, stopping at either end.
Tab and Shift+Tab cycle between the choices. Left and Right do not change the selection.
Selecting a choice scrolls it into view. Enter activates the selected choice only when it is visible.
The Enter hint appears only beside the selected choice. Escape always denies, even when Allow is selected.
Clicking a control also answers the request. Pasted text cannot approve a request.

Use PageUp, PageDown, Home, End, or the mouse wheel to scroll the dialog.

The host prefers the interactive client focused on the initiating CLI pane, then the acting client, then the last active interactive client.
Startup requests wait for an interactive client. If that client disconnects, the host reassigns the prompt. Watchers cannot answer.
Matching requests from client copies share one decision. Each client has a queue of prompts.

Reload and stop cancel obsolete requests. Late answers cannot grant permissions to replacement runtimes.
Grants use the existing permission cache. Denial preserves earlier grants and rejects `yinz-wait-for-permissions`.
A plugin can request permission again. Reload is also a way to retry.

During initialization, chain protected operations with `yinz-then` after
`(yinz-wait-for-permissions permissions)`.
No plugin-side `HideSelf` call is needed.

## Apply background configuration

`load_plugins` is session-wide. Apply changes with the existing reconfiguration command:

```sh
yinz action reconfigure --kdl 'load_plugins { "file:/absolute/path/palette.scm" { shared true; }; }'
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

## Test a background plugin

In an integration test, use `(test-session "load" (hash "path" "./palette.scm"
"headless" #t))` to create a background plugin. `"headless"` selects a background
start; whether the plugin has a pane follows its declaration. The `"reload"`, `"stop"`, and
`"status"` operations manage its identity. Wait for lifecycle state, logs, or
rendered content before asserting asynchronous behavior.

Tests declare grants in their options. Start a session with
`(test-session "start" (hash "autoGrantPermissions" #f))` to exercise the real
permission modal. A load can also set `"autoGrantPermissions"` to false.

## Inspect launch provenance

`(yinz-command (hash "GetPluginInfo" json-null))` returns `{pluginId, background, pane}` for the calling instance, including during `load()`.
`pane` is `true` or `false`, or `null` while a repository plugin is still resolving.
`(yinz-command (hash "GetPluginInfo" id))` returns the same information for another instance, or `null` if it no longer exists.
Inspection of another instance requires `ReadApplicationState`.

The background flag records how the host launched the plugin. Hide, show, reload, and client attachment do not change it.
Finder openers deliver to an existing background destination without a focus command.
Existing pane readers still receive focus, including suppressed readers. A missing reader opens as a
floating pane only if it declares one; otherwise it receives the message headless.
Explicit show and focus commands remain available to background plugins that declare a pane.

## Await a file or directory

`yinz-pick` requires `MessageAndLaunchOtherPlugins` and a connected acting client:

```scheme
(define result
  (yinz-pick (hash "kind" "directory")))
(yinz-then result (lambda (path) (unless (json-null? path) (yinz-log path))))
```

The deferred result resolves to a path, or `json-null` after dismissal, and rejects
on failure. The host closes the overlay and restores focus before delivering it.

Options use `"kind"` (`"file"` or `"directory"`), `"roots"`, `"extensions"`,
`"hidden"`, and `"timeoutMs"`. `roots`, when supplied, must contain exactly one
starting directory. It defaults to the initiating pane's working directory, where
a relative root also resolves. Browsing can leave that directory. Hidden entries
are excluded by default. Extensions match case-insensitively without leading dots
or glob syntax. Directory requests with extensions are errors.

There is no default interaction deadline. `(yinz-cancel! result)` asks the host
to close the picker. The deferred result settles when the host acknowledges the
request; a selection that wins the race still resolves normally.
An unreadable starting directory and an invalid path produce errors. One client can
have one active picker; a concurrent request fails as busy. Disconnect, caller
teardown, and driver failure release the resources.

Each request opens a fresh builtin Strider browser in a centered overlay. A
configured `strider` alias must resolve to `yinz:strider`. The request's options
replace the alias's own hidden-file and starting-directory settings. Persistent
configuration remains unchanged. The `file-finder` settings do not apply.

## Palette completion feedback

Palette actions and form submissions can return completion feedback, directly
or from a deferred callback:

```scheme
(hash "type" "complete" "notification" "Report saved"
      "view" (hash "type" "text" "title" "Report" "text" "Saved report contents"))
```

Omit `view` to close the palette. Return an ordinary view hash to navigate
without a notification. A callback that returns nothing closes the palette with
“Completed: <action label>”. Forms use their title. Incidental return values keep
the same closing behavior. Failed callbacks show a notification and retain the
inline error so the user can retry.

A `CommandPalette` close request closes immediately. Feedback waits for the callback to settle.
After close, the host ignores a returned view but still shows a completion message
or failure. Cancellation, stale replies, provider reload, and client disconnect
invalidate pending feedback. Notification text must be nonblank, contain no
terminal controls, and fit within the existing 256 KiB display-reply limit.
The host supplies plugin attribution. Notification policy can suppress or replace
messages, and the normal history, placement, and lifetime settings apply.

## Management palette and forms

The shared `yinz:session-palette`, `yinz:layout-palette`, `yinz:plugin-palette`,
and `yinz:configuration-palette` background plugins supply management commands by default.
`load_plugins clear-defaults=true` removes them unless the block explicitly loads them.
The Session Manager, Layout Manager, and Plugin Manager windows have been removed.
Their default shortcuts (`Ctrl o`, then `w`, `l`, or `p`) now open the command palette.
Replace custom bindings that launch these managers with `ToggleCommandPalette`.
Remove their entries from custom plugin aliases and layouts.
The `welcome` layout now opens a normal terminal layout with access to the palette.

Use **Switch session…** for running or saved local sessions. Selecting a saved session resurrects it.
**Find tab…** and **Find pane…** search all running sessions on the current server.
Before leaving for a tab or pane in another session, Yinz asks that session whether it is still open.
If it has closed, or another tab has taken its ID, the palette stays open and asks you to select again.
A running session from a Yinz build without this check cannot confirm a tab or pane. Use **Switch session…** for it.
**New session…** accepts an optional name. **Configure…** adds layout selection and a directory field.
Kill, deletion, and disconnection commands require confirmation. Cancel has initial focus.
Use Page Up and Page Down to read all confirmation details.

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

Use **Configuration…** to search and edit settings, configuration sections, and key bindings.
The theme picker handles theme settings.
**Apply to session** changes every client until the session ends. **Save permanently** writes
the managed configuration file. Settings that take effect at startup offer only the latter.
Changes to a section stay in a draft until you choose **Review and apply draft…**.
Closing the palette discards the draft. Going back to an earlier page keeps what you already
put in the draft.
Saving a section permanently without changing it saves the values that the editor showed, so
a change that you tried in the session can be kept. Once you edit the section, **Save
permanently** writes only the edits in the draft unless you approve a wider save. The form
names the session changes the draft leaves out. If saving requires the whole plugin list,
the confirmation shows which plugins will also become permanent. If another file overrides
a drafted shortcut and changes a client's binding, the confirmation shows the action that
client will run.
Clients and the saved configuration can hold different values. If applying a change would also
add, replace, remove or reorder something that you did not edit, or overwrite a different value
of something that you did, a confirmation names the entry, the client or saved configuration,
and its current value. Nothing is written before you confirm. If the full list exceeds
40,000 bytes before escaping, the editor refuses the write. Apply smaller changes instead.
**Reset override…** applies only the named reset. Go back and save other draft edits first.
A value that only differs in the
field you edit is replaced without asking, unless it changed after you opened the editor.
Setting a value that another file in the configuration directory overrides is refused.
If the configuration changed after you opened the editor, the change is refused and the draft
stays open. **Reload configuration (keep draft)** reapplies the draft to the current
configuration and keeps entries that others added. A reloaded setting shows the value that will
be written. Every edit still reaches the chosen destination, even if your client already has
the value from someone else.
Some edits can only be written as a whole entry or section. After a reload, that can copy a
change that someone made only in the session to the saved configuration. The confirmation lists
each such value, and an entry that the saved configuration does not have yet as not set.
If the draft removes a nested value and someone else removed the entry around it from only some
of the configurations being changed, applying the draft puts that entry back without the value.
The confirmation then lists the entry as not set.

SDK forms accept optional `actions`. Each action has `"id"`, `"label"`, and a `"run"` procedure taking `(values context)`.
The callback receives current field values keyed by field ID, like `"onSubmit"`.
Return a view to continue, or raise an error to keep the form open with an inline error.
Set `"confirmation"` to `#t` to put Cancel before Submit and show scrollable confirmation details.

All choice fields support typing to search their options. Left and Right select adjacent options.
Steel adds a **Browse…** action alongside text entry for `file` and `directory` fields.
Steel releases palette input while the picker is open, updates only the selected field
and preserves all values on cancellation. Browsing requires `MessageAndLaunchOtherPlugins`.

[Rust providers](PLUGIN_SDK.md#rust-command-palette) supply the action and picker handling.
Save the full draft from `Execute` and return it in `Reply::Fields` on selection or cancellation.
Omitting a text field clears it.

Dynamic nested action sources refresh once per second while visible.
Refresh preserves the query and selected action ID. Navigation and dismissal invalidate pending refreshes.
Each client and opening has separate state. Sources must search the complete inventory before pagination.
Use an action view’s `initialQuery` to retain a search when a page link opens the next view.
Each reply still has a limit of 100 actions and 256 KiB.
The session provider reserves two action slots for page navigation.

Only report an operation as completed after a host acknowledgment.
For commands without replies, the session provider reports that it requested the operation.

### Disconnect target query

`(yinz-command "GetDisconnectTargets")` return the IDs of ordinary clients that `DisconnectOtherClients` will
remove, excluding the initiating client. Watchers remain connected. Requires
`ReadApplicationState`. Each synchronous query has a separate response channel
and a 100 ms timeout; send failures, timeout, and closed channels return errors.
Recheck the IDs before disconnecting and request confirmation again if they
changed. Revalidation and disconnection are separate operations, so connections
can still change between them.

Plugins can format timestamps in the acting client's zone with
`(yinz-client-timezone)` and `(yinz-client-utc-offset epoch-ms)`. Both accept an
optional client ID and return `json-null` when unavailable. Subscribe to
`ClientTimezoneChanged` to invalidate per-client displays; the event identifies
the subject separately from the callback actor. Client listings and palette
contexts also include `timezone`. See [the SDK reference](PLUGIN_SDK.md#client-timezones)
for supported rule strings, offset selectors and server-local compatibility.


For browser-facing plugins, use the embedded [safe HTML and web routing SDK](PLUGIN_SDK.md#safe-html-and-web-sdk).
It provides opaque markup, sanitized Markdown, authenticated routes, deferred
agent views, frozen page/asset publication and overridable render hooks over
the existing native transport.

The builtin `web` plugin is the default web plugin. It declares no pane, and only
the session serving `web { enabled true }` loads it, headless, through the
default `web` alias (`yinz:web`, `shared true`). It serves the mobile agent app
described in [WEB.md](WEB.md#builtin-mobile-app). To change its title, redefine
the `web` alias with a `title` setting. To customize it further, point
`web { plugin "…" }` at your own plugin, which calls
[`yinz-web-agent-app`](PLUGIN_SDK.md#standard-agent-app) and wraps its hooks
or [adds sections](PLUGIN_SDK.md#adding-a-section).
Unlike the builtin, a custom web plugin must request `RunCommands`.

## Rust clock

On Linux or macOS, try the pane in `example-plugins/rust-clock`. This workspace
member uses the SDK at `../../yinz-plugin-sdk` with the `ui` feature. Its manifest
requires `render` and grants `RunCommands` for a fixed `/usr/bin/true` probe. The pane shows the
plugin ID from a typed reply and displays `Probe ok` when the matching command
result arrives.

From the repository root in a Yinz session, build and stage the example.
The manifest shows the Cargo build command. Cargo places the binary in the
workspace target directory, while `./rust-clock` must be inside the manifest
directory. Copy both files together before launching.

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

`yinz plugins docs guide` includes all four files after the Scheme examples.

## Rust manifest examples

The [examples package](../example-plugins/rust-plugin-examples) builds six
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
`palette-table` and `marker-project` as shared background plugins. Bind
`notification-policy` to the notification hook, `agent-waiting` to agent_waiting,
or `custom-web` to the web plugin setting. Use the absolute staged file URL.

Review the executable before running it. A native plugin can access your files
as your user. Manifest permissions govern host calls only. Declare the pane and
worker roster in the manifest and subscribe during load. Grants are fixed for
that generation. To change them, edit the staged manifest and use
`yinz plugins reload "file:$stage"` in the session. Keep the same URL.
Run `cargo x test -p rust-plugin-examples` for the Harness examples.
