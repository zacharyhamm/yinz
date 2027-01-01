# Plugin lifecycle and permissions

External plugins run as the server user. Review the executable, build
command and manifest before loading one. Manifest permissions control
access to host commands only.

For a first plugin, start with the [standalone Rust pane](PLUGIN_SDK.md#start-outside-the-workspace)
or [runner walkthrough](PLUGIN_RUNNERS.md#runner-walkthrough). In a Yinz
checkout, try the [Rust clock](#rust-clock).

## Read offline

`yinz plugins docs` maps filenames to chapters. Use `yinz plugins docs sdk`
for Rust or `yinz plugins docs runners` for the runner protocol. Extract
the Markdown with `jq`.

```sh
yinz plugins docs guide | jq -r .content
```

`guide` includes the four clock files. `schema` returns raw JSON Schema.
Other file links refer to the Yinz checkout.

## Manage a plugin

Inside Yinz, check a manifest before loading it. To target a session, put
`--session NAME` before `plugins`.

```sh
yinz plugins check ./panel/plugin.kdl --json
yinz plugins start ./panel/plugin.kdl
yinz plugins list --running --json
yinz plugins log ./panel/plugin.kdl
yinz plugins reload ./panel/plugin.kdl
yinz plugins stop ./panel/plugin.kdl
```

- `start` loads in the background or returns an existing ID, even during
  loading or after failure. Use `action start-or-reload-plugin` for a
  foreground launch.
- `reload` rereads a loaded plugin, keeping its ID, settings and sharing.
  Verify the [runtime status](#read-runtime-status) after either command.
- `stop` removes all client copies, registrations, subscriptions, pending
  requests and hidden panes.

These commands preserve focus. Plain `plugins list` reports managed
manifests, parse errors and builtins.

### Check a manifest

`plugins check panel` checks a builtin or alias offline, falling back
to the managed `panel/plugin.kdl`. Use `--file ./panel/plugin.kdl` to
select a manifest directly. To check and launch with identical settings,
use the same absolute file URL or configured alias.

The static check validates the manifest, runner, launch and build commands,
entrypoint and provider JSON. It runs no code. A missing file the build
can produce raises a warning. `--json` includes diagnostics, permissions,
pane and runner information. Check exit status even with JSON.

Build first. Use `yinz plugins check ./panel/plugin.kdl --handshake` only
for a trusted runner advertising `describe`. The probe starts the parent,
reports protocol and capabilities, initializes it and requests `Describe`
within 30 seconds. It stops before `Load`. Missing capabilities or a pane
mismatch fail the check.

## Select an identity

Use a plugin ID, path, URL or name. Yinz resolves bare names as aliases,
then builtin tags, then managed manifests. Use `yinz:` to force a builtin.
The normalized location and configuration identify the plugin.

Without `--configuration-json`, `plugins start` tries an existing identity,
then a `load_plugins` declaration, then alias defaults or empty settings.
A declaration read from disk can supply `shared true` before reconfiguration.
An ambiguous match lists the candidates. To select one, pass a JSON map
of strings (`{}` selects empty settings).

```sh
yinz plugins reload ./panel/plugin.kdl --configuration-json '{"shared":"true"}' --json
```

Lifecycle commands apply session-wide. Shared plugins have one runtime.
Others have one per interactive client, with [cleanup on detach](PLUGIN_SDK.md#when-cleanup-runs).

## File locations and manifests

Yinz tries the declared path first. For a missing relative path it then tries
the user plugin directory and finally the site plugin directory. Setting
`user_plugin_dir` explicitly disables site lookup. An existing invalid candidate
stops the search. Absolute paths have no fallback.

On Linux and macOS, `file:tools` and `file:tools/plugin.kdl` share
identity when they resolve to the same manifest, including in the user or
site plugin directory. With the same configuration, `LaunchOrFocusPlugin`
focuses the existing pane with its edits intact or reuses the running
headless instance. Changing the configuration can start another instance.

Parent directories may be symlinks. The final `plugin.kdl` must be a
regular file and cannot be a symlink. [Git aliases](GIT_PLUGINS.md) must
select the manifest explicitly.

Choose `exec` or a case-sensitive [configured runner](PLUGIN_RUNNERS.md#runners).
`plugins check` lists available names for an unknown runner.
[Declare workers](PLUGIN_RUNNERS.md#named-workers) and
[permissions](#answer-a-permission-request) in the manifest.
Supply the executable or a [build command](PLUGIN_RUNNERS.md#exec-with-build-example).
Yinz runs the build in the manifest directory for each fresh launch, later
client instance and reload. It times out after 600 seconds. A second
reload during a build is refused. Stop cancels the build.

If a parent symlink moves from installation A to B, `file:tools` now targets B.
Find A's original ID with `yinz plugins list --running`. For example, if A is
`plugin_10`, use `yinz plugins reload plugin_10` to reread the location and
switch that instance to B, or `yinz plugins stop plugin_10` to stop A.
Starting B separately can leave both installations running.

## Read runtime status

Run `yinz plugins list --running --json` after starting or reloading.
A successful command means the host scheduled the work. Use `plugins status`
with a builtin tag, alias, `yinz:` URL or ID in a local session. For remote
sessions use the global `--remote` option with `plugins list --running`
or `plugins log`.

| Field | Meaning |
|---|---|
| `state` | `loading`, `running` or `failed`. A running plugin can still be initializing. Yinz retains `awaiting_permission` only for compatibility with older servers |
| `pane` | `true`, `false` for headless or `null` pending declaration |
| `latest_error` | Up to 8 KiB, with `[elided]` for omitted text |
| `runner_name`, `runner_version`, `protocol_version` | Handshake details when available copies agree. A failed copy can leave others running |
| `subscriptions` | Event names across copies. Data watches add `PluginDataChanged` |
| `permissions` | Granted names. An empty list grants none. Builtins have all grants and report `null` |
| `commands` | [Named commands](#named-commands) registered by the plugin |

The running list also reports `hooks` and client-to-plugin `key_interceptors`
beside `plugins`. The screen can report interceptors slightly later or
omit them on timeout. Older servers can omit registration data.

`yinz plugins log TARGET` distinguishes an unloaded plugin from one with
no messages. Without a session the status is unknown. History follows the
absolute manifest path or exact builtin location across runs and
configurations. Look there for startup diagnostics, exit status and the
first 64 KiB of stderr. A failed identity can still be inspected or reloaded.

Before switching an alias or symlink from A to B, save A's absolute manifest
path from `location`. Reload by ID. During the build, `yinz plugins log plugin_N`
shows progress in A's log. The old plugin can stay `running`. A previous
`latest_error` remains visible until success or a new failure.

- On success, check the same ID for B's `location` and a cleared `latest_error`.
  The ID now selects B's log. Read the build history with
  `yinz plugins log /absolute/path/to/A/plugin.kdl`.
- On build failure, A keeps serving. The ID selects A's log. Follow the
  error's command for B's compiler output and retry by ID.

Without a live instance the CLI resolves current configuration and paths.
Use absolute paths to avoid selecting another installation.

### Show what a key does

List effective bindings or check one key across modes.

```sh
yinz plugins keys
yinz plugins keys "Ctrl y"
```

```json
{"client":2,"keys":[{"mode":"normal","key":"Ctrl y","actions":["Copy"],"plugin":null}]}
```

`client` is the last client to press a key, falling back to the lowest
attached ID or `null` for session settings. Entries sort by mode and key.
Actions run in order. Even an empty binding claims a key. Configuration
(`plugin: null`) overrides plugin defaults. Among defaults the lowest
plugin ID wins.

An empty `keys` list means no configured binding. The palette, interceptors
and key layers may still consume the key. Invalid input or a missing
session reply returns an error. `NewTab` and `OverrideLayout` omit swap
layouts. Unrepresentable actions include an error and still bind the key.

Actions can include plugin configuration values from your bindings. Check the output for secrets
before you share it.

### Recover a retired pane

Check `yinz plugins log plugin_10` with the affected ID. A v1 runner can
capture 16 MiB of output and 4 MiB of diagnostics. Frame text is separate,
but the entire escaped Finished payload must fit in 96 MiB. Shorten the
offending output, rebuild, restage and reload by ID. Launch by location
if the ID is gone.

## Answer a permission request

Yinz grants only the permissions listed in `plugin.kdl` at load time. It answers
requests privately without a dialog. If a request includes any undeclared
permission, Yinz denies the whole request and keeps the original grants.
Review what the plugin needs before editing its `permissions`
declaration, for example `permissions "ReadApplicationState"`. Then reload the
plugin with `yinz plugins reload file:tools` using your plugin's location.

## Panes are declared

For a manifest plugin, put one of these declarations in `plugin.kdl`.

- `pane` always gives the plugin a pane.
- `pane unless="view" value="headless"` gives it a pane unless the load configuration
  sets `view` to exactly `headless`.

Omit `pane` to run headless. The runner must support `render` whenever the
declaration gives the plugin a pane. Reload after editing the manifest.

Headless plugins never receive `Key`, `Mouse`, `PastedText` or `Visible`,
even when subscribed. `InterceptKeyPresses` delivers `InterceptedKeyPress`.
Commands that require the plugin's own pane fail.

| Launch | Declared | Undeclared |
|---|---|---|
| `load_plugins`, `plugins start`, background `LoadNewPlugin`, headless hooks, pickers | Hidden pane record | No pane. Events arrive by subscription |
| `LaunchPlugin`, `yinz plugin --`, `New*PluginPane`, foreground `LoadNewPlugin`, `start-or-reload-plugin` outside configured overlay slot selection | Pane as requested | Headless. When the declaration is known at acknowledgement, the CLI prints `<location> runs headless: it declares no pane` before `plugin_N` |
| `LaunchOrFocusPlugin` outside configured overlay slot selection | Focus or launch | Reuses a running headless instance. Only runners that support `pipe` receive the private `launch_or_focus` message. Replaces a failed or crashed instance or starts a new one headless if absent. |
| `yinz pipe --plugin`, keybind pipes, plugin messages to a missing destination | Floating, unfocused | Headless. Delivery requires runner support for `pipe`. A directed CLI pipe reports an error if support is missing. |
| `ReplacePane` hooks, in-place opens | In place | Headless. The target pane stays, even with `--close-replaced-pane` |
| Layouts, new tabs, resurrection, pane tabs, multipane children | The layout slot | Slot removed, one notification per location, plugin unloaded |
| `close-pane --pane-id plugin_N`, `ClosePluginPane` | Close, then unload | Unload |
| `focus-pane-id plugin_N` | Focus | Error: the plugin runs headless |
| Other actions and plugin commands naming `plugin_N` (rename, pin, float, move, resize, scroll, stack, break to a tab, hide, show) | Act on the pane | Error: the plugin runs headless. A plugin command with no reply logs it |

The last line of a launch response is the ID. Git resolution and builds
can return it before Yinz knows the pane declaration. Use
`yinz plugins stop plugin_10` to cancel or [check runtime status](#read-runtime-status)
for the result.

Errors before placement leave a fresh foreground launch without a pane.
A layout slot can display the error. Press `r` on the pane tab bar to retry
a failed Git overlay. A failed multipane child leaves the other child in
the container's place. Background failures appear in status and logs.

Reload reads the declaration again. Dropping `pane` removes an existing
pane and keeps the plugin headless, except in a layout slot, where the
plugin unloads. Adding `pane` creates a hidden background record or an
unfocused floating pane. After an early foreground failure, a retry honors
the requested placement or an existing overlay slot. In-place retries float.

## Apply background configuration

Reconfigure background plugins for the whole session. Add `--write` to
save the change.

```sh
yinz action reconfigure --kdl 'load_plugins { "file:/absolute/path/palette/plugin.kdl" { shared true; }; }'
yinz action reconfigure --kdl 'load_plugins clear-defaults=true {}'
```

Omit `load_plugins` to keep the current set. A block adds entries unless
`clear-defaults=true` replaces the set. Changed settings create a new
identity. Removing an entry stops only configuration-owned instances.
Independent and host-required instances keep running.

A stopped entry stays stopped until you start it or remove and re-add
it. Source edits require `plugins reload TARGET`. Reconfiguration errors
return nonzero. Check [runtime status](#read-runtime-status) for failures
after scheduling.

## Overlay plugin tabs

List aliases or locations in `config.kdl` in display order. Labels default
to entry names. Use `overlay_tab_plugins {}` to disable grouping.

```kdl
overlay_tab_plugins {
    "yinz:strider" label="Files"
    "yinz:configuration" label="Settings"
}
```

Aliases supply settings and working directories. Duplicate locations fail
validation. A directory and its manifest count as one. Missing relative
files are checked on load.

`LaunchPlugin`, `LaunchOrFocusPlugin` and `OpenPluginPaneFloating` select
and load a matching tab. Explicit layout slots, destination tabs,
replacements and background loads keep their requested placement. Each
plugin must declare a pane. [Launch replies](PLUGIN_PROTOCOL.md#pane-and-agent-launch-replies)
can name it before preparation finishes.

The first launch captures caller cwd, terminal metadata and explicit
configuration. Hiding preserves the group. Close and reopen it to apply edits.

## Default text size

Set tiled and floating plugin sizes in `config.kdl` by alias or location.

```kdl
plugin_text_sizes {
    tab-bar "compact"
    "file:my-panel" "compact"
    "yinz:strider" "125%"
}
```

Native windows accept 50, 60, 70, 80, 90, 100, 110, 125, 150, 175, 200,
250 or 300 percent with the `%` sign. Zoom preserves the ratio.

- The tab bar defaults to `compact` (80%). The status bar, compact bar
  and pane titles follow it. Set either bar separately to override it.
- Other plugins default to `normal` (100%). Overlays and ANSI terminals
  always use normal text.
- A [window shortcut](native-terminal.md#text-size-of-one-pane) overrides
  a focused pane until reset, close or detach. Unfocusable bars use only
  the configuration.

Reload the configuration after moving or installing files. Yinz warns on
unmatched or conflicting entries. It skips unmatched entries and uses
normal size for conflicts.

## Management palette and forms

With `load_plugins clear-defaults=true`, re-add the palette providers you
need. Bind `ToggleCommandPalette` to open the palette.

| Provider | Commands |
|---|---|
| `plugin-palette` | **Plugins…** to focus, reload or close an instance. **Load plugin…** to set location, configuration and placement. |
| `session-palette` | **Switch session…** or `yinz action open-sessions` |
| `layout-palette` | **Layouts…** to manage saved layouts |
| `configuration-palette` | **Configuration…** to edit settings. Use absolute folders. Reload discards drafts. |

## Inspect launch provenance

`GetPluginInfo(null)` returns `{pluginId, background, pane}` even during
`load`. `pane` is nullable until the declaration is known. With
`ReadApplicationState`, `GetPluginInfo(id)` inspects another instance
and returns `null` if it no longer exists.

`background` records the initial launch across reload, hide, show and
attachment. Finder openers leave background destinations unfocused and
focus existing pane readers, even suppressed ones. New readers float if
they declare a pane. Otherwise they receive the message headless.

## Named commands

A shared parent (`shared true`) advertising `pipe` can register up to 64
commands. `SetCommands` replaces the list without a permission grant.
An empty list clears it. A rejected update leaves it intact.

Names need at least two dot-separated parts and at most 64 bytes total.
Use lowercase letters, digits, `_` and `-`. Each name has one owner.
Descriptions accept 1 KiB of text with tabs and newlines but no other
controls. Describe the expected payload.

Bind a command with `MessagePlugin` and no URL.

```kdl
keybinds {
    normal {
        bind "Alt p" { MessagePlugin { name "pr.open"; payload "42"; }; }
    }
}
```

A key, `yinz pipe --name pr.open -- '42'` or `MessageToPlugin` without a
destination routes privately to the owner. **Unregistered names broadcast
to all plugins.** An explicit plugin URL or ID always wins. Unload, reload
and crashes remove registrations. Register again in `load`.

### Call a command and read its reply

```sh
yinz plugins call pr.open '42'
```

The payload is optional. The CLI prints the reply and a newline. Errors
go to stderr with nonzero status.

| Error | Meaning |
|---|---|
| `not_found` | No running plugin has registered the name. A session started by an older Yinz lists no commands. |
| `failed` | The plugin answered with an error. |
| `stopped` | The plugin became unavailable, crashed, reloaded or unloaded. The outcome is unknown. |
| `the command gave no reply` | The plugin released the pipe without answering. |
| `no reply within 30 seconds` | The outcome is unknown. The plugin is not cancelled and can still finish. |

Yinz never retries. The plugin acts for the last client to press a key
or, with none attached, the instance owner.

If `call` is set, answer with `ReplyToCall`. It needs no permission.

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

To reply later, save `call`. The host accepts the first reply from that
instance or its workers. If refused for exceeding 32 MiB, try a shorter reply.

For a registered name, `yinz pipe --name pr.open -- '42'` waits indefinitely
for a reply. With stdin each line is a call. EOF, key messages and
`MessageToPlugin` messages have no `call`.

### Run a host command from the CLI

Start the `host-command` alias to register `yinz.host` for the CLI.

```sh
yinz plugins start host-command
yinz plugins call yinz.host '{"GetPaneInfo":{"Terminal":1}}'
yinz plugins call yinz.host '{"RenameTerminalPane":[1,"build"]}'
```

The alias sets `shared true`. Starting `yinz:host-command` directly omits
it, so the instance logs the reason and stops. Calls then report `not_found`.

Supply a JSON `PluginCommand` and read its bare reply. See `PluginCommand`
and `CommandReplies` in `yinz plugins docs schema`.

- Prefer explicit pane or tab IDs. Otherwise the [CLI client selection](#call-a-command-and-read-its-reply)
  applies. Use absolute paths.
- A `null` acknowledgment only confirms acceptance. Query state to check
  the outcome. `GetPaneInfo` returns `null` for missing panes and screen timeouts.
- `Notify.click` goes to `host-command` and has no effect.

| Refused | Reason |
|---|---|
| Commands that need no permission, such as `Subscribe`, `SetTimeout` and `GetYinzVersion` | They concern only the plugin that sends them. |
| Commands that need `InterceptInput` | They would take over the user's input for `host-command`. |
| Registrations, such as providers, default keybindings, highlights, close guards and data watches | `host-command` would own them. |
| Commands that answer by a later event, such as `RunCommand`, `WebRequest`, `ListClients` and `CallCommand` | The call has ended by then. Use the shell or the matching `yinz` command. |
| `RunAction` | Its result also arrives by event. `yinz action` runs actions from the CLI. |
| `ExecCmd` | It reports success even if nothing runs. Use the shell. |
| Commands that open a pane near or in place of the plugin | `host-command` has no pane. |
| `GrantPluginPermissions` | Yinz rejects this command because the manifest fixes permissions at load time. |

`yinz plugins log host-command` records each completed command and calling
pane without arguments. Direct plugin calls are refused. A plugin with
`RunActionsAsUser` can still invoke `CliPipe`.

### Call a command from another plugin

Subscribe to `CustomMessage`, then send `CallCommand { id, name, payload }`
with `MessageAndLaunchOtherPlugins`. Choose a correlation `id` of at most
1 KiB per caller. `payload` is optional text.

The command acknowledges immediately. Match `id` in the later
`CustomMessage("command-result", json)`. Its `result` is `{ "Ok": text }`
or `{ "Err": { "kind": kind, "message": text } }`. The
[CLI error kinds](#call-a-command-and-read-its-reply) apply. During reload
a call can return `not_found`. An oversized reply can return `failed`.

- A refused call sends no result. An accepted call sends at most one.
  A silent provider sends none. Set a timeout with `SetTimeout` or Rust
  `host.sleep` and ignore late results. Yinz never cancels or retries.
- The provider sees `call` and source `Plugin(caller)`. It acts for the
  caller's client, falling back to the instance owner on disconnect.
- Self-calls run after the current hook returns. Never block a hook waiting
  for a result. Reloading or unloading the caller drops outstanding results.
- Keep each escaped payload and result within 95 MiB to leave room for
  the envelope. `ReplyToCall` also limits unescaped text to 32 MiB.

The [repository example](../yinz-plugin-sdk/src/unit/consumer/examples/command_call.rs)
includes both sides and a timeout.

## Rust clock

From the Yinz repository root on Linux or macOS, build and stage
`example-plugins/rust-clock` inside a running session. The clock uses
the local SDK's `ui` feature and `RunCommands` for a fixed `/usr/bin/true`
probe. The manifest builds on launch and reload, but Cargo leaves the
binary in the workspace target directory. Stage both files together
under the workspace so Cargo can still find the package.

```sh
stage="$PWD/target/clock-pane"
cargo build -p rust-clock &&
    mkdir -p "$stage" &&
    cp example-plugins/rust-clock/plugin.kdl "$stage/" &&
    cp target/debug/rust-clock "$stage/rust-clock.new" &&
    mv "$stage/rust-clock.new" "$stage/rust-clock" &&
    yinz action launch-or-focus-plugin "file:$stage"
```

Look for the plugin ID and `Probe ok`. Press `x` to start a one-second
timer. After edits, repeat the block, replacing the last line with
`yinz plugins reload "file:$stage"`. Keep `&&` after `mv` so a failed
build never reloads a stale binary. Reload resets the count.
Stop with `yinz plugins stop "file:$stage"`.

Run the SDK and whole-app checks from the repository root. The session
test stages a private prebuilt binary and omits the build declaration.

```sh
cargo x test -p rust-clock
cargo x integration-test -E 'test(rust_clock_manifest_session)' -j 16
```

## Rust manifest examples

From the repository root, stage a [sample](../example-plugins/rust-plugin-examples)
in a fresh directory. Keep the binary beside the manifest. Preserve the
static directory for `custom-web`.

```sh
name=forms
cargo build --locked -p rust-plugin-examples --bins &&
    stage=$(mktemp -d) &&
    cp -R "example-plugins/rust-plugin-examples/$name/." "$stage/" &&
    cp "target/debug/$name" "$stage/" &&
    yinz plugin --floating -- "file:$stage"
```

- `forms` demonstrates Markdown and keyboard input.
- For `palette-table`, `marker-project`, `busy-agent-guard` or `agent-stack`,
  replace the last line with
  `yinz plugins start "file:$stage" --configuration-json '{"shared":"true"}'`.
- For `notification-policy` or `agent-waiting`, bind the staged file URL
  to the `notification` or `agent_waiting` hook. For `custom-web`, set the
  web plugin to that URL.

Inspect `yinz plugins log "file:$stage"`. Unload with
`yinz plugins stop "file:$stage"`. To load a shared plugin at startup,
move the files to a permanent directory and use its absolute path.

```kdl
load_plugins {
    "file:/absolute/path/busy-agent-guard" { shared true; }
}
```

`busy-agent-guard` [blocks closure](PLUGIN_SDK.md#guard-a-pane-against-closing)
while a tracked agent is busy. After Esc, Claude may report busy until
its next update. Exit Claude, unload the guard or follow
[recovery steps](AGENT_CLI.md#inspect-and-recover) after verifying that
the turn stopped and the editor is empty.

`agent-stack` uses [`ArrangePanes`](PLUGIN_PROTOCOL.md#arranging-a-tabs-panes)
to stack agents in the right third of a mixed tab. Other panes occupy
the left two thirds. It rearranges only when panes open, close or change
agent membership. It logs refusals and retries on the next pane update.
Fullscreen, hidden floating stack members and selectable borderless
plugins can prevent arrangement.

Run `cargo x test -p rust-plugin-examples` for the Harness examples.

## Migrating from Steel

Yinz ignores `.scm`, `.ss` and `.sld` files during discovery and rejects
explicit script references. Back up your configuration and plugins on
each host. Remove the reserved `steel` runner key, `yinz:repl` layout
entries and `yinz repl` scripts.

[Port the plugin](PLUGIN_SDK.md#porting-scheme-plugins) and declare its
v1 executable or configured runner in `plugin.kdl`. Run
`yinz plugins check ./panel/plugin.kdl` before loading it. Update aliases,
background loads, hooks, bindings, layouts, saved sessions and remote commands.
For Git, commit the port and name the manifest in `entrypoint`.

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

## Migrating from Hocus

Stop all servers sharing the database and upgrade each host before
restarting. Replace old aliases in custom configuration and scripts.

- Use `agent-service` for `hocus-agentd` and its endpoint, summary and
  completion settings. Use `project-store` for `hocus-store`.
- Drop the `hocus-` prefix from `new-agent`, `duplicate-agent` and
  `fork-agent` aliases. Use the `OpenAgents` action for the Agents view.
- Use `yinz hooks install` to replace managed hooks. Use `yinz agent codex`
  or `yinz agent muse` to launch agents. Completion pipes use `llm_complete`
  and `llm_complete_result`.
- Remove chat, notes and todos plugins, `note-*` and `todo-*` actions and
  stale copies of the `yinz-notes-todos` skill. Old records remain on disk.

The store migrates `shared:hocus` to `shared:yinz`, except jobs, which
move to `plugin:yinz:retired-chat`. Retired schedules no longer execute.
A destination collision rolls back the migration. Resolve it before retrying.
